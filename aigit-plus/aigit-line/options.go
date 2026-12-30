package main

import (
	"maps"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 只在所属命令上接收选项。通用选项可以放在各层之间。
func checkOptions(app *kit.App) {
	args := os.Args[1:]
	cmd, tail := "", "[PATH] [COMMAND]"
	seen := map[string]bool{}
	positions := 0
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "--" || arg == "-h" || arg == "--help" {
			return
		}
		if !strings.HasPrefix(arg, "-") {
			if cmd == "" && actions[arg] != "" {
				cmd = arg
				tail = map[string]string{"undo": "<COMMIT>", "back": "<COMMIT> <PATH>", "try": "[COMMAND]"}[cmd]
				positions = 0
				delete(seen, "-C")
				delete(seen, "--json")
			} else if cmd == "try" && trials[arg] != "" {
				cmd += " " + arg
				tail = map[string]string{"go": "<NUMBER>", "save": "[RESULT]", "start": "[DESCRIPTION]", "end": "<NUMBER|--land|--none>"}[arg]
				positions = 0
				delete(seen, "-C")
				delete(seen, "--json")
			} else {
				positions++
			}
			continue
		}
		key, _, assigned := strings.Cut(arg, "=")
		if strings.HasPrefix(key, "-C") && key != "-C" {
			key, assigned = "-C", true
		}
		if strings.HasPrefix(key, "-m") && key != "-m" {
			key, assigned = "-m", true
		}
		label := map[string]string{"-C": "目录", "--limit": "LIMIT", "--only": "ONLY", "-m": "MESSAGE"}[key]
		valid := key == "-C" || key == "--json" || key == "--limit" && cmd == "" || key == "--only" && cmd == "undo" || cmd == "try end" && (key == "-m" || key == "--land" || key == "--none")
		usage := strings.TrimSpace(strings.TrimSpace("aigit-line "+cmd) + " [OPTIONS] " + tail)
		if !valid || assigned && label == "" {
			message := "unexpected argument '" + key + "' found"
			if tail != "" && cmd != "try" {
				message += "\n\n  tip: to pass '" + key + "' as a value, use '-- " + key + "'"
				if positions > 0 || seen["--land"] || seen["--none"] {
					usage = "aigit-line " + cmd + " " + tail
				}
			}
			app.UsageError(message, usage)
		}
		if label != "" {
			if !assigned {
				i++
				if i >= len(args) || strings.HasPrefix(args[i], "-") {
					app.UsageError("a value is required for '"+key+" <"+label+">' but none was supplied", "")
				}
			}
		}
		if seen[key] {
			if label != "" {
				key += " <" + label + ">"
			}
			app.UsageError("the argument '"+key+"' cannot be used multiple times", usage)
		}
		seen[key] = true
	}
}

func configureHelp(app *kit.App) {
	cmd := kit.FirstCommand("--limit")
	if cmd == "help" {
		cmd = kit.HelpCommand()
	}
	sub := ""
	if cmd == "try" {
		for _, arg := range os.Args[1:] {
			if trials[arg] != "" {
				sub = arg
				break
			}
		}
	}
	options := map[string][]string{"": {"limit"}, "undo": {"only"}, "try end": {"land", "none", "message"}}
	name := strings.TrimSpace(cmd + " " + sub)
	for _, key := range []string{"limit", "only", "land", "none", "message"} {
		app.Flags.Lookup(key).Hidden = !slices.Contains(options[name], key)
	}
	usage := app.Flags.Usage
	app.Flags.Usage = func() {
		if actions[cmd] == "" {
			usage()
		} else {
			about := actions[cmd]
			if sub != "" {
				about = trials[sub]
			}
			labels := map[string]string{"undo": "<COMMIT>", "back": "<COMMIT> <PATH>", "try": "[COMMAND]", "try start": "[DESCRIPTION]", "try save": "[RESULT]", "try go": "<NUMBER>", "try end": "<NUMBER|--land|--none>"}
			kit.Line(about + "\n\n用法：aigit line " + name + " [OPTIONS] " + labels[name] + "\n\n选项：\n" + app.OptionsText())
		}
		if name == "try" || actions[cmd] == "" {
			commands := actions
			if name == "try" {
				commands = trials
			}
			kit.Line("\n命令：")
			for _, key := range slices.Sorted(maps.Keys(commands)) {
				kit.Line("  " + key + "  " + commands[key])
			}
		}
	}
}
