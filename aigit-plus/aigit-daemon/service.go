package main

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const name = "aigit-daemon"

func service(cmd *exec.Cmd) error {
	_, err := cmd.Output()
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		return kit.Errorf("service", "%s 失败：%s", cmd.Args[0], strings.TrimSpace(string(exit.Stderr)))
	}
	if err != nil {
		return kit.Errorf("service", "启动 %s 失败：%v", cmd.Args[0], kit.SystemError(err))
	}
	return nil
}

func systemctl(args ...string) error {
	return service(exec.Command("systemctl", append([]string{"--user"}, args...)...))
}

func unsupported() string {
	if os.Getenv("AIGIT_NO_SERVICE") == "1" {
		return "设了 AIGIT_NO_SERVICE=1，不登记登录服务"
	}
	if runtime.GOOS == "linux" && systemctl("show-environment") != nil {
		return "这里没有可用的 systemd 用户服务，后台底座装不上。中断的工作要手动接着做"
	}
	return ""
}

func installed(home string) bool {
	isFile := func(path string) bool {
		info, err := os.Stat(path)
		return err == nil && info.Mode().IsRegular()
	}
	if !isFile(filepath.Join(home, "service")) {
		return false
	}
	if runtime.GOOS == "windows" {
		return true
	}
	file, err := servicePath()
	return err == nil && isFile(file)
}

func unit(program, path string) string {
	escape := strings.NewReplacer(`\`, `\\`, `"`, `\"`, "%", "%%", "\n", `\n`, "\r", `\r`)
	return fmt.Sprintf(`[Unit]
Description=aigit background work

[Service]
Type=exec
KillMode=process
Environment="%s"
ExecStart=:"%s" run
Restart=always
RestartSec=60

[Install]
WantedBy=default.target
`, escape.Replace("PATH="+path), escape.Replace(program))
}

func plist(program, path string) string {
	xml := strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;")
	return fmt.Sprintf(`<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>%s</string>
<key>ProgramArguments</key><array><string>%s</string><string>run</string></array>
<key>EnvironmentVariables</key><dict><key>PATH</key><string>%s</string></dict>
<key>AbandonProcessGroup</key><true/>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>60</integer>
</dict></plist>
`, name, xml.Replace(program), xml.Replace(path))
}

func servicePath() (string, error) {
	base := os.Getenv("XDG_CONFIG_HOME")
	if runtime.GOOS == "darwin" || !filepath.IsAbs(base) {
		home := kit.HomeDir()
		if home == "" {
			return "", kit.Errorf("service", "找不到用户目录")
		}
		if runtime.GOOS == "darwin" {
			return filepath.Join(home, "Library", "LaunchAgents", name+".plist"), nil
		}
		base = filepath.Join(home, ".config")
	}
	return filepath.Join(base, "systemd", "user", name+".service"), nil
}

// 用户改过的服务文件不能被重新安装或卸载覆盖。
func current(file, backup string) ([]byte, error) {
	data, err := os.ReadFile(file)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	saved, err := os.ReadFile(backup)
	if err != nil || !bytes.Equal(data, saved) {
		return nil, kit.Errorf("service", "%s 已由用户编辑，保留原文件，请核对后重跑", file)
	}
	return data, nil
}

func install(home string) (bool, error) {
	if err := os.MkdirAll(home, 0o777); err != nil {
		return false, err
	}
	program, err := kit.PluginLauncher()
	if err != nil {
		return false, err
	}
	backup := filepath.Join(home, "service")
	if runtime.GOOS == "windows" {
		saved, _ := os.ReadFile(backup)
		if err := windowsTask(program, "0"); err != nil {
			return false, err
		}
		return string(saved) != program, kit.WriteAtomic(backup, []byte(program))
	}
	file, err := servicePath()
	if err != nil {
		return false, err
	}
	found, err := current(file, backup)
	if err != nil {
		return false, err
	}
	path := os.Getenv("PATH")
	text := unit(program, path)
	if runtime.GOOS == "darwin" {
		text = plist(program, path)
	}
	changed := string(found) != text
	if changed {
		if err := os.MkdirAll(filepath.Dir(file), 0o777); err != nil {
			return false, err
		}
		for _, dest := range []string{backup, file} {
			if err := kit.WriteAtomic(dest, []byte(text)); err != nil {
				return false, err
			}
		}
	}
	if runtime.GOOS == "darwin" {
		if changed && found != nil {
			if err := service(exec.Command("launchctl", "unload", file)); err != nil {
				return false, err
			}
		}
		return changed, service(exec.Command("launchctl", "load", "-w", file))
	}
	if err := systemctl("daemon-reload"); err != nil {
		return false, err
	}
	if err := systemctl("enable", name); err != nil {
		return false, err
	}
	action := "start"
	if changed {
		action = "restart"
	}
	return changed, systemctl(action, name)
}

func uninstall(home string) (bool, error) {
	backup := filepath.Join(home, "service")
	if runtime.GOOS == "windows" {
		if err := windowsTask("", "1"); err != nil {
			return false, err
		}
	} else {
		file, err := servicePath()
		if err != nil {
			return false, err
		}
		found, err := current(file, backup)
		if err != nil {
			return false, err
		}
		if found != nil {
			if runtime.GOOS == "darwin" {
				err = service(exec.Command("launchctl", "unload", "-w", file))
			} else {
				err = systemctl("disable", "--now", name)
			}
			if err != nil {
				return false, err
			}
			if err := os.Remove(file); err != nil {
				return false, err
			}
		}
	}
	err := os.Remove(backup)
	if os.IsNotExist(err) {
		return false, nil
	}
	return err == nil, err
}

func windowsTask(program, remove string) error {
	const script = `
$ErrorActionPreference = 'Stop'
$name = $env:AIGIT_TASK_NAME
$existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($existing -and $existing.Description -ne $name) { throw "Scheduled task $name already exists" }
if ($env:AIGIT_TASK_REMOVE -eq '1') {
    if ($existing) {
        Stop-ScheduledTask -TaskName $name
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
    }
} else {
    $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $periodic = New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)
    $action = New-ScheduledTaskAction -Execute $env:AIGIT_TASK_PROGRAM -Argument 'run'
    $options = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $name -Description $name -Trigger @($trigger, $periodic) -Action $action -Settings $options -User $user -Force | Out-Null
    Start-ScheduledTask -TaskName $name
}
`
	cmd := exec.Command("powershell.exe", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script)
	cmd.Env = append(os.Environ(), "AIGIT_TASK_NAME="+name, "AIGIT_TASK_REMOVE="+remove, "AIGIT_TASK_PROGRAM="+program)
	return service(cmd)
}
