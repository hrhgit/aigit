package kit

import (
	"os"
	"slices"
	"strings"

	"github.com/spf13/pflag"
)

// Subcommand 处理无位置参数的子命令。平台插件另有带参数的命令，复用 Command。
func (a *App) Subcommand(commands map[string]string) string {
	cmd, args := a.Command(commands)
	if len(args) > 0 {
		a.Unexpected(cmd, args[0], "")
	}
	return cmd
}

func (a *App) Command(commands map[string]string, hidden ...string) (string, []string) {
	a.checkOptions(hidden, false)
	return a.command(commands, nil, hidden)
}

// RequireCommand 按声明顺序列出必选子命令。隐藏命令只从帮助中隐去，参数错误仍按 --json 输出。
func (a *App) RequireCommand(commands map[string]string, order []string, hidden ...string) (string, []string) {
	a.CheckOptions()
	return a.command(commands, order, hidden)
}

func (a *App) command(commands map[string]string, order, hidden []string) (string, []string) {
	names := order
	usageLine := a.Name + " [OPTIONS] " + a.commandArg()
	if len(order) == 0 {
		for name := range commands {
			names = append(names, name)
		}
		slices.Sort(names)
	}
	usage := a.Flags.Usage
	a.Flags.Usage = func() {
		for _, arg := range os.Args[1:] {
			if about, ok := commands[arg]; ok {
				Line(a.commandHelp(arg, about))
				return
			}
		}
		usage()
		Line("\n命令：")
		for _, name := range names {
			if !slices.Contains(hidden, name) {
				Line("  " + name + "  " + commands[name])
			}
		}
	}
	args := a.Parse()
	if len(args) == 0 && len(order) > 0 {
		a.UsageError("'"+a.Name+"' requires a subcommand but one was not provided\n  [subcommands: "+strings.Join(order, ", ")+", help]", usageLine)
	}
	if len(args) == 0 {
		return "", nil
	}
	if args[0] == "help" {
		if len(args) == 1 {
			a.Flags.Usage()
			exitPlugin(0)
		}
		args = args[1:]
		if about, ok := commands[args[0]]; ok {
			Line(a.commandHelp(args[0], about))
			exitPlugin(0)
		}
	}
	if _, ok := commands[args[0]]; !ok {
		a.UsageError("unrecognized subcommand '"+args[0]+"'", usageLine)
	}
	return args[0], args[1:]
}

func (a *App) commandHelp(cmd, about string) string {
	tail := "[OPTIONS]"
	if a.RequiredCommand && a.UsageTail != "" {
		tail = a.UsageTail
	}
	return about + "\n\n用法：" + a.Name + " " + cmd + " " + tail + "\n\n选项：\n" + a.OptionsText()
}

func (a *App) commandArg() string {
	if a.RequiredCommand {
		return "<COMMAND>"
	}
	return "[COMMAND]"
}

func (a *App) UsageError(message, usage string) {
	message = "error: " + message
	if usage != "" {
		message += "\n\nUsage: " + usage
	}
	message += "\n\nFor more information, try '--help'."
	if a.JSON && !a.StreamCommand {
		a.exit(&Error{Code: "usage", Message: message}, 2)
	}
	complain("%s", message)
	exitPlugin(2)
}

func (a *App) Unexpected(cmd, arg, tail string) {
	usage := a.Name + " " + cmd + " [OPTIONS]"
	if cmd == "" {
		usage = a.Name + " [OPTIONS] [COMMAND]"
	}
	a.UsageError("unexpected argument '"+arg+"' found", strings.TrimSpace(usage+" "+tail))
}

// OptionsUsed 列出子命令后已经给出的通用选项，供缺参数时报用法。
func (a *App) OptionsUsed(cmd string) string {
	var options string
	after := cmd == ""
	args := os.Args[1:]
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "--" {
			break
		}
		if arg == cmd {
			after = true
			continue
		}
		if arg == "-C" || strings.HasPrefix(arg, "-C") {
			if after {
				options += " -C <目录>"
			}
			if arg == "-C" {
				i++
			}
		} else if arg == "--json" && after {
			options += " --json"
		}
	}
	return options
}

// CheckOptions 供自己处理多级子命令的插件在 Parse 前核对重复选项、缺值和开关。
func (a *App) CheckOptions() {
	a.RequiredCommand = true
	a.StrictOptions = true
	a.checkOptions(nil, true)
}

func (a *App) checkOptions(hidden []string, detailed bool) {
	args := os.Args[1:]
	cmd, used := "", ""
	hasArg, committedArg := false, false
	seen := map[string]bool{}
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "--" || arg == "--help" || arg == "-h" || !a.RequiredCommand && (arg == "-V" || arg == "--version") {
			return
		}
		if !strings.HasPrefix(arg, "-") {
			if cmd == "" {
				cmd = arg
				used = ""
				delete(seen, "json")
				delete(seen, "C")
			} else {
				hasArg = true
			}
			continue
		}
		key, value, assigned := strings.Cut(arg, "=")
		name := strings.TrimPrefix(key, "--")
		if strings.HasPrefix(key, "-C") {
			name = "C"
			assigned = key != "-C"
		}
		flag := a.option(key, name)
		if flag != nil {
			name = flag.Name
		}
		usage := strings.TrimSpace(a.Name+" "+cmd) + used
		if used == "" {
			usage += " [OPTIONS]"
		}
		if cmd == "" {
			usage += " " + a.commandArg()
		}
		if detailed && flag != nil {
			if cmd == "" && name != "json" && name != "C" {
				a.JSON = wantsJSON(args)
				a.UsageError("unexpected argument '"+key+"' found\n\n  tip: '"+FirstCommand()+" "+key+"' exists", usage)
			}
			if assigned && flag.Value.Type() == "bool" {
				a.JSON = wantsJSON(args)
				pendingDir := i >= 2 && args[i-2] == "-C"
				usage = a.invalidValueUsage(cmd, key, seen, pendingDir, committedArg)
				a.UsageError("unexpected value '"+value+"' for '"+key+"' found; no more were expected", usage)
			}
		}
		if a.RequiredCommand && (cmd == "" && name != "json" && name != "C" || key == "--C" || key == "-json") {
			flag = nil
		}
		if flag == nil || flag.Hidden && !slices.Contains(hidden, cmd) || assigned && flag.Value.Type() == "bool" {
			a.JSON = wantsJSON(args) && !(a.RequiredCommand && slices.Contains(hidden, cmd))
			a.unexpectedOption(cmd, arg, usage, hasArg)
		}
		label := key
		if name == "C" {
			label = "-C"
		} else if flag.Shorthand != "" {
			label = "--" + name
		}
		if flag.NoOptDefVal == "" {
			value, _ := pflag.UnquoteUsage(flag)
			label += " <" + value + ">"
			if !assigned {
				i++
				if a.RequiredCommand && i < len(args) && len(args[i]) >= 2 && args[i][0] == '-' && args[i][1] != '-' && a.Flags.ShorthandLookup(args[i][1:2]) == nil {
					a.JSON = wantsJSON(args)
					short := args[i][:2]
					if detailed {
						a.unexpectedOption(cmd, short, usage, hasArg)
					}
					a.UsageError("unexpected argument '"+short+"' found\n\n  tip: to pass '"+short+"' as a value, use '-- "+short+"'", a.Name+" "+cmd+" "+a.UsageTail)
				}
				if i == len(args) || strings.HasPrefix(args[i], "-") {
					a.JSON = wantsJSON(args)
					a.UsageError("a value is required for '"+label+"' but none was supplied", "")
				}
			}
		}
		if seen[name] && flag.Value.Type() != "stringArray" && (a.StrictOptions || name != "json" && name != "C") {
			a.JSON = wantsJSON(args) && !(a.RequiredCommand && slices.Contains(hidden, cmd))
			usage := strings.TrimSpace(a.Name + " " + cmd + " [OPTIONS]")
			if detailed && cmd == "" {
				usage = a.Name + " [OPTIONS] " + a.commandArg()
			} else if a.UsageTail != "" {
				usage += " " + strings.Replace(a.UsageTail, "[OPTIONS] ", "", 1)
			}
			a.UsageError("the argument '"+label+"' cannot be used multiple times", usage)
		}
		seen[name] = true
		committedArg = hasArg
		used += " " + label
	}
}

func (a *App) option(key, name string) *pflag.Flag {
	if len(key) == 2 && key[0] == '-' {
		return a.Flags.ShorthandLookup(key[1:])
	}
	return a.Flags.Lookup(name)
}

// clap 在读到开关附带的值时立即报错。此时单独给出的上一个目录还在等确认，
// 已确认的参数按声明的组显示，未读完的位置参数保留完整用法。
func (a *App) invalidValueUsage(cmd, key string, seen map[string]bool, pendingDir, committedArg bool) string {
	dir := seen["C"] && !pendingDir
	if cmd == "" {
		if dir || seen["json"] {
			key = "<-C <目录>|--json>"
		}
		return a.Name + " " + key + " " + a.commandArg()
	}
	usage := a.Name + " " + cmd
	if dir {
		usage += " -C <目录>"
	}
	if seen["json"] || key == "--json" {
		usage += " --json"
	}
	var group []string
	groupUsed := false
	a.Flags.VisitAll(func(flag *pflag.Flag) {
		if flag.Name != "C" && flag.Name != "json" && !flag.Hidden {
			group = append(group, "--"+flag.Name)
			groupUsed = groupUsed || seen[flag.Name]
		}
	})
	if groupUsed {
		usage += " <" + strings.Join(group, "|") + ">"
	} else if key != "--json" {
		usage += " " + key
	}
	if a.UsageTail != "" {
		tail := strings.TrimPrefix(a.UsageTail, "[OPTIONS] ")
		if committedArg {
			tail = strings.TrimSuffix(tail, "...")
		}
		usage += " " + tail
	}
	return usage
}

func (a *App) unexpectedOption(cmd, arg, usage string, hasArg bool) {
	msg := "unexpected argument '" + arg + "' found"
	if suggested := a.suggestion(arg); suggested != "" {
		label, _, _ := strings.Cut(suggested, " ")
		tail := a.UsageTail
		if tail == "" {
			tail = "[OPTIONS]"
		}
		usage = a.Name + " " + cmd + " " + strings.Replace(tail, "[OPTIONS]", suggested, 1)
		msg += "\n\n  tip: a similar argument exists: '" + label + "'"
	} else if a.RequiredCommand && a.UsageTail != "" && cmd != "" {
		msg += "\n\n  tip: to pass '" + arg + "' as a value, use '-- " + arg + "'"
		tail := strings.TrimPrefix(a.UsageTail, "[OPTIONS] ")
		if hasArg {
			usage = strings.TrimSuffix(usage, " [OPTIONS]")
			if strings.HasPrefix(tail, "[") {
				tail = "<" + strings.Trim(tail, "[]") + ">"
			}
		}
		usage += " " + tail
	}
	a.UsageError(msg, usage)
}

// FirstCommand 找出子命令，用它来声明该命令的选项。
func FirstCommand(skip ...string) string {
	args := os.Args[1:]
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "-C" || slices.Contains(skip, arg) {
			i++
			continue
		}
		if arg == "--" {
			break
		}
		if !strings.HasPrefix(arg, "-") {
			return arg
		}
	}
	return ""
}

// WantsJSON 判断参数错误是否也要按 JSON 输出。
func WantsJSON() bool { return wantsJSON(os.Args[1:]) }

// HelpCommand 找出 help 后面要看的命令。
func HelpCommand() string {
	args := os.Args[1:]
	for i, arg := range args {
		if arg == "help" && i+1 < len(args) {
			return args[i+1]
		}
	}
	return ""
}

// suggestion 只给出相近的选项名，实际解析仍只接受声明的名字。
func (a *App) suggestion(arg string) string {
	if !a.StrictOptions || !strings.HasPrefix(arg, "--") {
		return ""
	}
	name := strings.TrimPrefix(arg, "--")
	var best string
	score := 0
	a.Flags.VisitAll(func(f *pflag.Flag) {
		if f.Hidden || f.Name == "C" || f.Name == "json" {
			return
		}
		common := 0
		for i := range min(len(name), len(f.Name)) {
			if name[i] != f.Name[i] {
				break
			}
			common++
		}
		if common == 1 && len(name) >= 3 && len(f.Name) >= 3 && name[1] == f.Name[2] {
			common++
		}
		if common < 2 && !(len(name) >= 3 && len(f.Name) >= 3 && strings.HasSuffix(f.Name, name[1:])) {
			return
		}
		if common+1 <= score {
			return
		}
		score = common + 1
		best = "--" + f.Name
		if f.NoOptDefVal == "" {
			label, _ := pflag.UnquoteUsage(f)
			best += " <" + label + ">"
		}
	})
	return best
}
