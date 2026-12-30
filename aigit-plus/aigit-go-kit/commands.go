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
	var names []string
	for name := range commands {
		names = append(names, name)
	}
	slices.Sort(names)
	usage := a.Flags.Usage
	a.Flags.Usage = func() {
		for _, arg := range os.Args[1:] {
			if about, ok := commands[arg]; ok {
				Line(about + "\n\n用法：" + a.Name + " " + arg + " [OPTIONS]\n\n选项：\n" + a.options())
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
	a.checkOptions(hidden)
	args := a.Parse()
	if len(args) == 0 {
		return "", nil
	}
	if args[0] == "help" {
		if len(args) == 1 {
			a.Flags.Usage()
			os.Exit(0)
		}
		args = args[1:]
		if about, ok := commands[args[0]]; ok {
			Line(about + "\n\n用法：" + a.Name + " " + args[0] + " [OPTIONS]\n\n选项：\n" + a.options())
			os.Exit(0)
		}
	}
	if _, ok := commands[args[0]]; !ok {
		a.UsageError("unrecognized subcommand '"+args[0]+"'", a.Name+" [OPTIONS] [COMMAND]")
	}
	return args[0], args[1:]
}

func (a *App) UsageError(message, usage string) {
	message = "error: " + message
	if usage != "" {
		message += "\n\nUsage: " + usage
	}
	message += "\n\nFor more information, try '--help'."
	if a.JSON {
		a.exit(&Error{Code: "usage", Message: message}, 2)
	}
	complain("%s", message)
	os.Exit(2)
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

func (a *App) checkOptions(hidden []string) {
	args := os.Args[1:]
	cmd, used := "", ""
	seen := map[string]bool{}
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "--" || arg == "--help" || arg == "-h" || arg == "-V" || arg == "--version" {
			return
		}
		if !strings.HasPrefix(arg, "-") {
			if cmd == "" {
				cmd = arg
				used = ""
			}
			continue
		}
		key, _, assigned := strings.Cut(arg, "=")
		name := strings.TrimPrefix(key, "--")
		if strings.HasPrefix(key, "-C") {
			name = "C"
			assigned = key != "-C"
		}
		flag := a.Flags.Lookup(name)
		usage := strings.TrimSpace(a.Name + " " + cmd + used)
		if used == "" {
			usage += " [OPTIONS]"
			if cmd == "" {
				usage += " [COMMAND]"
			}
		}
		if flag == nil || flag.Hidden && !slices.Contains(hidden, cmd) || assigned && flag.NoOptDefVal != "" {
			a.JSON = wantsJSON(args)
			a.UsageError("unexpected argument '"+arg+"' found", usage)
		}
		label := key
		if name == "C" {
			label = "-C"
		}
		if flag.NoOptDefVal == "" {
			value, _ := pflag.UnquoteUsage(flag)
			label += " <" + value + ">"
			if !assigned {
				i++
				if i == len(args) || strings.HasPrefix(args[i], "-") {
					a.JSON = wantsJSON(args)
					a.UsageError("a value is required for '"+label+"' but none was supplied", "")
				}
			}
		}
		if seen[name] && name != "json" && name != "C" {
			a.JSON = wantsJSON(args)
			a.UsageError("the argument '"+label+"' cannot be used multiple times", strings.TrimSpace(a.Name+" "+cmd+" [OPTIONS]"))
		}
		seen[name] = true
		used += " " + label
	}
}
