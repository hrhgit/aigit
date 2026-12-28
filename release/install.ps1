<#
.SYNOPSIS
    aigit 安装、升级与退回脚本（Windows PowerShell）。
.DESCRIPTION
    将 aigit 安装到 ~/.local/aigit/<版本>/，用目录联接（Junction，无需管理员权限）把
    ~/.local/aigit/current 指向当前版本。默认从 ~/aigit-releases/（可用 AIGIT_RELEASE_DIR 改）
    按 SemVer 查找本机平台最新版；仅在显式提供 -BaseUrl 或 AIGIT_RELEASE_URL 时才走网络下载。
#>

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [Alias("Archive")]
    [string]$From = "",

    [string]$Version = "",
    [switch]$Rollback,
    [string]$BaseUrl = "",
    [string]$Target = "x86_64-pc-windows-gnu",
    [string]$Sha256 = "",
    [string]$Sha256File = "",
    [int]$Keep = 3,
    [string]$InstallDir = "",
    [switch]$NoModifyPath,
    [switch]$NoInstallSkill,
    [switch]$Force,
    [switch]$DryRun,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Show-Usage {
    @"
用法：powershell -ExecutionPolicy Bypass -File release\install.ps1 [参数] [本地压缩包路径或 URL]

不给来源时默认在 ~\aigit-releases\（可用 AIGIT_RELEASE_DIR 改）里按 SemVer 找本机平台最新版。

参数：
  -From, -Archive <路径|URL>   指定本地 .zip 路径或完整下载地址
  -Version <X.Y.Z>             安装或切换到指定版本（已装过则直接切换）
  -Rollback                    退回上一版（不删除当前版本）
  -BaseUrl <URL>               从指定下载基地址拉取（也可设 AIGIT_RELEASE_URL；须配合 -Version）
  -Target <triple>             目标平台（默认 x86_64-pc-windows-gnu）
  -Sha256 <hex>                显式指定期望的 SHA256（64 位十六进制）
  -Sha256File <路径|URL>       显式指定 .sha256 文件路径或 URL（默认同路径加 .sha256）
  -Keep <N>                    最多保留最近 N 个版本（默认 3）
  -InstallDir <目录>           安装根目录（默认 AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
  -NoModifyPath                不修改 Windows 用户 PATH
  -NoInstallSkill              不安装/更新全局 AI 技能（SKILL.md）
  -Force                       即使同一版本已装好也重新安装
  -DryRun                      只打印将要执行的步骤，不改动磁盘或 PATH
  -Help                        显示本说明
"@ | Write-Output
}

function Fail-Step {
    param([string]$Step, [string]$Reason, [string]$Hint = "")
    [Console]::Error.WriteLine("安装失败（步骤：$Step）：$Reason")
    if ($Hint) { [Console]::Error.WriteLine("建议：$Hint") }
    exit 1
}

function Test-IsUrl { param([string]$Value); return $Value -match '^(https?|file)://' }

function Assert-ValidVersion {
    param([string]$Ver)
    if (-not $Ver) { Fail-Step "检查版本号" "版本号为空" "请通过 -Version <X.Y.Z> 指定版本号" }
    if ($Ver -match '^\.' -or $Ver -match '[/\\\s]' -or $Ver -like '*..*' -or $Ver -eq 'current') {
        Fail-Step "检查版本号" "版本号不合法：$Ver" "版本号应类似 0.1.0，不能包含路径分隔符或空格"
    }
}

function Strip-LeadingV {
    param([string]$Ver)
    if ($Ver.StartsWith('v')) { return $Ver.Substring(1) }
    return $Ver
}

function Parse-SemVer {
    param([string]$Ver)
    if (-not ($Ver -match '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$')) { return $null }
    $pre = if ($Matches.ContainsKey(4) -and $Matches[4]) { [string]$Matches[4] } else { "" }
    return @{ Major = [int64]$Matches[1]; Minor = [int64]$Matches[2]; Patch = [int64]$Matches[3]; Pre = $pre }
}

function Compare-SemVer {
    param([hashtable]$A, [hashtable]$B)
    foreach ($k in @("Major", "Minor", "Patch")) {
        if ($A[$k] -ne $B[$k]) { return $(if ($A[$k] -gt $B[$k]) { 1 } else { -1 }) }
    }
    if (-not $A.Pre -and -not $B.Pre) { return 0 }
    if (-not $A.Pre) { return 1 }
    if (-not $B.Pre) { return -1 }
    $pa = @($A.Pre -split '\.'); $pb = @($B.Pre -split '\.')
    $m = [Math]::Min($pa.Count, $pb.Count)
    for ($i = 0; $i -lt $m; $i++) {
        if ($pa[$i] -eq $pb[$i]) { continue }
        $na = $pa[$i] -match '^[0-9]+$'; $nb = $pb[$i] -match '^[0-9]+$'
        if ($na -and $nb) { return $(if ([int64]$pa[$i] -gt [int64]$pb[$i]) { 1 } else { -1 }) }
        if ($na) { return -1 }
        if ($nb) { return 1 }
        return [string]::CompareOrdinal($pa[$i], $pb[$i])
    }
    if ($pa.Count -ne $pb.Count) { return $(if ($pa.Count -gt $pb.Count) { 1 } else { -1 }) }
    return 0
}

function Find-LocalVersionArchive {
    param([string]$Dir, [string]$Ver, [string]$Plat)
    $name = "aigit-$Ver-$Plat.zip"
    foreach ($cand in @((Join-Path (Join-Path $Dir $Ver) $name), (Join-Path (Join-Path $Dir "v$Ver") $name), (Join-Path $Dir $name))) {
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return $cand }
    }
    return ""
}

# 已装的当前版本也参加比较，比发行包都新时答的路径是空的，免得重跑安装反而降级。
function Find-LatestLocalArchive {
    param([string]$Dir, [string]$Plat, [string]$CurrentVer)
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return $null }
    $best = $null
    $candidates = New-Object System.Collections.Generic.List[object]
    foreach ($d in @(Get-ChildItem -LiteralPath $Dir -Directory -ErrorAction SilentlyContinue)) {
        if (-not $d) { continue }
        $ver = Strip-LeadingV $d.Name
        $cand = Join-Path $d.FullName "aigit-$ver-$Plat.zip"
        if (Test-Path -LiteralPath $cand -PathType Leaf) { $candidates.Add(@{ Ver = $ver; Prio = 1; Path = $cand }) }
    }
    $suffix = "-$Plat.zip"
    foreach ($f in @(Get-ChildItem -LiteralPath $Dir -File -Filter "aigit-*$suffix" -ErrorAction SilentlyContinue)) {
        if (-not $f) { continue }
        $ver = Strip-LeadingV $f.Name.Substring(6, $f.Name.Length - 6 - $suffix.Length)
        $candidates.Add(@{ Ver = $ver; Prio = 0; Path = $f.FullName })
    }
    $found = @($candidates | Where-Object { $null -ne (Parse-SemVer $_.Ver) }).Count -gt 0
    if (-not $found) { return $null }
    $candidates.Add(@{ Ver = $CurrentVer; Prio = -1; Path = "" })
    foreach ($c in $candidates) {
        $parsed = Parse-SemVer $c.Ver
        if ($null -eq $parsed) { continue }
        if ($null -eq $best) { $best = @{ Ver = $c.Ver; Parsed = $parsed; Prio = $c.Prio; Path = $c.Path } }
        else {
            $cmp = Compare-SemVer $parsed $best.Parsed
            if ($cmp -gt 0 -or ($cmp -eq 0 -and $c.Prio -gt $best.Prio)) {
                $best = @{ Ver = $c.Ver; Parsed = $parsed; Prio = $c.Prio; Path = $c.Path }
            }
        }
    }
    return $best
}

function Get-CurrentVersion {
    param([string]$Root)
    $cur = Join-Path $Root "current"
    if (-not (Test-Path -LiteralPath $cur)) { return "" }
    $item = Get-Item -LiteralPath $cur -Force
    if ($item.PSObject.Properties['Target'] -and $item.Target) {
        $targetPath = if ($item.Target -is [array]) { $item.Target[0] } else { [string]$item.Target }
        return Split-Path -Leaf $targetPath
    }
    return ""
}

function Test-InstalledVersion {
    param([string]$Root, [string]$Ver)
    if (-not $Ver) { return $false }
    return (Test-Path -LiteralPath (Join-Path (Join-Path (Join-Path $Root $Ver) "bin") "aigit.exe") -PathType Leaf)
}

function Infer-VersionFromName {
    param([string]$PathOrUrl)
    $name = [System.IO.Path]::GetFileName($PathOrUrl)
    if ($name -match '\.zip$') { $name = $name.Substring(0, $name.Length - 4) }
    if (-not $name.StartsWith("aigit-")) { return "" }
    $name = $name.Substring(6)
    foreach ($suffix in @("-x86_64-pc-windows-gnu", "-x86_64-pc-windows-msvc", "-aarch64-pc-windows-msvc", "-x86_64-unknown-linux-gnu", "-aarch64-unknown-linux-gnu")) {
        if ($name.EndsWith($suffix)) { $name = $name.Substring(0, $name.Length - $suffix.Length); break }
    }
    return Strip-LeadingV $name
}

function Infer-VersionFromReleaseTxt {
    param([string]$FilePath)
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) { return "" }
    $first = (Get-Content -LiteralPath $FilePath -TotalCount 1)
    if ($first -match '^aigit\s+v?(\S+)') { return $Matches[1] }
    return ""
}

function Switch-CurrentJunction {
    param([string]$Root, [string]$Ver)
    $linkPath = Join-Path $Root "current"
    $targetDir = Join-Path $Root $Ver
    if ($DryRun) {
        Write-Host "[dry-run] 将切换目录联接（Junction）：$linkPath -> $targetDir"
        return
    }
    $prevTarget = ""
    if (Test-Path -LiteralPath $linkPath) {
        $item = Get-Item -LiteralPath $linkPath -Force
        if (-not ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
            Fail-Step "切换当前版本" "$linkPath 已存在且不是目录联接" "请手动备份并移除 $linkPath 后重试"
        }
        if ($item.PSObject.Properties['Target'] -and $item.Target) {
            $prevTarget = if ($item.Target -is [array]) { $item.Target[0] } else { [string]$item.Target }
        }
        # 只删除联接点本身，不删除目标目录里的文件。
        [System.IO.Directory]::Delete($linkPath, $false)
    }
    try {
        $null = New-Item -ItemType Junction -Path $linkPath -Target $targetDir -Force
    } catch {
        if ($prevTarget -and (Test-Path -LiteralPath $prevTarget)) {
            try { $null = New-Item -ItemType Junction -Path $linkPath -Target $prevTarget -Force } catch {}
        }
        Fail-Step "切换当前版本" "创建目录联接 $linkPath -> $targetDir 失败：$($_.Exception.Message)" "检查 $Root 目录权限与文件系统是否支持 NTFS 联接"
    }
}

function Get-RemovedBins {
    param([string]$OldBinDir, [string]$NewBinDir)
    if (-not $OldBinDir -or -not (Test-Path -LiteralPath $OldBinDir -PathType Container) -or -not (Test-Path -LiteralPath $NewBinDir -PathType Container)) { return @() }
    $removed = New-Object System.Collections.Generic.List[string]
    foreach ($f in @(Get-ChildItem -LiteralPath $OldBinDir -File -ErrorAction SilentlyContinue | Sort-Object Name)) {
        if ($f -and -not (Test-Path -LiteralPath (Join-Path $NewBinDir $f.Name))) { $removed.Add($f.Name) }
    }
    return @($removed)
}

function Write-RemovedBinsNotice {
    param([string]$OldVer, [string]$NewVer, [string[]]$Removed)
    if (-not $Removed -or $Removed.Count -eq 0) { return }
    $names = $Removed -join '、'
    if ($OldVer -eq $NewVer) { Write-Host "重装后的版本 $NewVer 不包含原目录中的程序：$names（已随旧目录换下，未留在 current\bin）。" }
    else { Write-Host "版本 $NewVer 不包含上一版 $OldVer 中的程序：$names（已随旧版换下，未留在 current\bin）。" }
}

function Read-History {
    param([string]$Root)
    $histFile = Join-Path $Root ".history"
    if (-not (Test-Path -LiteralPath $histFile -PathType Leaf)) { return @() }
    return @(Get-Content -LiteralPath $histFile | Where-Object { $_.Trim() -ne "" })
}

function Write-History {
    param([string]$Root, [string[]]$Items)
    $histFile = Join-Path $Root ".history"; $tmpFile = Join-Path $Root ".history.tmp.$PID"
    Set-Content -LiteralPath $tmpFile -Value ($Items -join "`n") -Encoding UTF8
    Move-Item -LiteralPath $tmpFile -Destination $histFile -Force
}

function Push-History {
    param([string]$Root, [string]$Ver)
    $existing = @(Read-History $Root | Where-Object { $_ -ne $Ver -and (Test-InstalledVersion $Root $_) })
    Write-History $Root ($existing + $Ver)
}

# 删掉不再用的版本目录。新版本此时已经放好，删不掉（多半是还在跑的 aigit-multi 同步程序占着它的 exe）
# 不算安装失败：留着，下次安装再删，并告诉用户哪个程序还在跑旧版本。
function Remove-OldBackup {
    param([string]$Dir)
    try {
        Remove-Item -LiteralPath $Dir -Recurse -Force -ErrorAction Stop
    } catch {
        # 进程记的是启动时的路径（常经 current 联接），所以按整个安装目录找。
        $busy = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase) } | ForEach-Object { "$($_.ProcessName)（PID $($_.Id)）" })
        $who = if ($busy.Count -gt 0) { "，还在跑旧程序：" + ($busy -join "、") } else { "" }
        Write-Warning "旧文件被占用，暂时留在 $Dir$who。新版本已装好；这些程序退出后旧文件会在下次安装时清掉。"
    }
}

function Prune-OldVersions {
    param([string]$Root, [string]$CurrentVer)
    $ordered = New-Object System.Collections.Generic.List[string]
    $addUnique = { param([string]$v); if ($v -and -not $ordered.Contains($v)) { $ordered.Add($v) } }
    & $addUnique $CurrentVer
    $hist = @(Read-History $Root); [array]::Reverse($hist)
    foreach ($v in $hist) { if (Test-InstalledVersion $Root $v) { & $addUnique $v } }
    if (Test-Path -LiteralPath $Root) {
        Get-ChildItem -LiteralPath $Root -Directory | Sort-Object LastWriteTimeUtc -Descending | ForEach-Object {
            if ($_.Name -ne "current" -and -not $_.Name.StartsWith(".") -and (Test-InstalledVersion $Root $_.Name)) { & $addUnique $_.Name }
        }
    }
    for ($i = $Keep; $i -lt $ordered.Count; $i++) {
        $oldDir = Join-Path $Root $ordered[$i]
        if ($DryRun) { Write-Host "[dry-run] 将清理旧版本：$oldDir（保留最近 $Keep 个版本）" }
        else { Write-Host "清理旧版本：$oldDir（保留最近 $Keep 个版本）"; Remove-OldBackup $oldDir }
    }
    # 上次因文件被占用没删掉的同版本备份，这次顺手再删一遍。
    if (-not $DryRun -and (Test-Path -LiteralPath $Root)) {
        Get-ChildItem -LiteralPath $Root -Directory -Force | Where-Object { $_.Name -like ".old-*" } | ForEach-Object {
            Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    if (-not $DryRun) {
        $kept = @(Read-History $Root | Where-Object { Test-InstalledVersion $Root $_ })
        if ($kept.Count -gt 0) { Write-History $Root $kept }
    }
}

function Ensure-UserPath {
    param([string]$Root)
    $binDir = Join-Path (Join-Path $Root "current") "bin"
    if ($NoModifyPath) {
        Write-Host "已指定 -NoModifyPath，未修改用户 PATH。"
        if ($DryRun) {
            Write-Host "如需加入 PATH，请手动添加目录：$binDir"
        }
        return
    }
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($null -eq $userPath) { $userPath = "" }
    $normTarget = $binDir.TrimEnd('\').ToLowerInvariant()
    $entries = @($userPath -split ';' | Where-Object { $_.Trim() -ne "" })
    $exists = $false
    foreach ($e in $entries) {
        if ($e.TrimEnd('\').ToLowerInvariant() -eq $normTarget) {
            $exists = $true
            break
        }
    }
    if ($exists) {
        Write-Host "PATH 已包含 $binDir，跳过重复添加。"
        return
    }
    if ($DryRun) {
        Write-Host "[dry-run] 将更新 Windows 用户环境变量 PATH（HKCU\Environment\Path）"
        Write-Host "[dry-run]   添加目录：$binDir"
        return
    }
    Write-Host "正在更新 Windows 用户环境变量 PATH（HKCU\Environment\Path）"
    Write-Host "  添加目录：$binDir"
    $newPath = if ($entries.Count -gt 0) { "$binDir;$($entries -join ';')" } else { $binDir }
    try {
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    } catch {
        Fail-Step "配置 PATH" "写入用户环境变量 PATH 失败：$($_.Exception.Message)" "请手动把 $binDir 加入用户 PATH，或使用 -NoModifyPath"
    }
}

function Test-InCurrentPath {
    param([string]$BinDir)
    $norm = $BinDir.TrimEnd('\').ToLowerInvariant()
    foreach ($e in ($env:PATH -split ';')) {
        if ($e.Trim().TrimEnd('\').ToLowerInvariant() -eq $norm) { return $true }
    }
    return $false
}

function Write-NextSteps {
    param([string]$Root)
    $binDir = Join-Path (Join-Path $Root "current") "bin"
    if (Test-InCurrentPath $binDir) {
        Write-Host "下一步：在目标仓库目录里运行 aigit setup（初始化中心、安装插件并自动接入 hosts\ 里的宿主 hook）。"
    } elseif ($NoModifyPath) {
        Write-Host "下一步："
        Write-Host "  1. 加入 PATH：当前 PowerShell 先执行 `$env:PATH = `"$binDir;`$env:PATH`"（持久生效请将 $binDir 加入用户环境变量 PATH）"
        Write-Host "  2. 在目标仓库目录里运行 aigit setup（初始化中心、安装插件并自动接入 hosts\ 里的宿主 hook）。"
    } else {
        Write-Host "下一步："
        Write-Host "  1. 生效 PATH：新开终端（图形界面或 IDE 启动的宿主需重新登录或重启宿主），或在当前 PowerShell 先执行：`$env:PATH = `"$binDir;`$env:PATH`""
        Write-Host "  2. 在目标仓库目录里运行 aigit setup（初始化中心、安装插件并自动接入 hosts\ 里的宿主 hook）。"
    }
}

function Get-SkillTargetRoots {
    if ($env:AIGIT_SKILLS_DIR) {
        return @($env:AIGIT_SKILLS_DIR.TrimEnd('\', '/'))
    }
    $roots = New-Object System.Collections.Generic.List[string]
    $roots.Add((Join-Path $HOME ".agents\skills"))
    $claudeDir = if ($env:CLAUDE_CONFIG_DIR) { $env:CLAUDE_CONFIG_DIR } else { Join-Path $HOME ".claude" }
    if (Test-Path -LiteralPath $claudeDir -PathType Container) { $roots.Add((Join-Path $claudeDir "skills")) }
    $codexDir = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $HOME ".codex" }
    if (Test-Path -LiteralPath $codexDir -PathType Container) { $roots.Add((Join-Path $codexDir "skills")) }
    return @($roots)
}

function Test-SkillDirHasSpecial {
    param([string]$Dir)
    foreach ($item in @(Get-ChildItem -LiteralPath $Dir -Recurse -Force -ErrorAction Stop)) {
        if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { return $true }
    }
    return $false
}

function Get-SkillDirManifest {
    param([string]$Dir)
    $rootFull = (Resolve-Path -LiteralPath $Dir).Path.TrimEnd('\', '/')
    $rows = New-Object System.Collections.Generic.List[string]
    foreach ($item in @(Get-ChildItem -LiteralPath $Dir -Recurse -Force -File -ErrorAction Stop)) {
        if ($item.Name -eq ".aigit-managed") { continue }
        $rel = $item.FullName.Substring($rootFull.Length).TrimStart('\', '/').Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $rows.Add("$hash  $rel")
    }
    $sorted = @($rows | Sort-Object { $_ })
    if ($sorted.Count -eq 0) { return "" }
    return ($sorted -join "`n") + "`n"
}

function Write-Utf8NoBom {
    param([string]$Path, [string]$Text)
    $enc = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Text, $enc)
}

function Install-OneSkillTo {
    param([string]$SrcDir, [string]$DstRoot, [string]$Name)
    $dst = Join-Path $DstRoot $Name
    if (Test-Path -LiteralPath $dst) {
        $item = Get-Item -LiteralPath $dst -Force
        if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            Write-Host "跳过全局技能 ${dst}：目标是符号链接或联接，已保留。"
            return
        }
        if (-not $item.PSIsContainer) {
            Write-Host "跳过全局技能 ${dst}：目标已存在且不是目录，已保留。"
            return
        }
        if (Test-SkillDirHasSpecial $dst) {
            Write-Host "跳过全局技能 ${dst}：目录含符号链接或联接，已保留。"
            return
        }
    }
    if (Test-SkillDirHasSpecial $SrcDir) {
        Write-Host "跳过全局技能 ${dst}：源目录含符号链接或联接。"
        return
    }
    $srcManifest = Get-SkillDirManifest $SrcDir
    $isUpdate = $false
    if (Test-Path -LiteralPath $dst -PathType Container) {
        $curManifest = Get-SkillDirManifest $dst
        if ($curManifest -eq $srcManifest) {
            if ($DryRun) { Write-Host "[dry-run] 全局技能已是最新：$dst" }
            return
        }
        $markerPath = Join-Path $dst ".aigit-managed"
        $markerText = ""
        if (Test-Path -LiteralPath $markerPath -PathType Leaf) {
            $markerText = [System.IO.File]::ReadAllText($markerPath).Replace("`r`n", "`n")
        }
        if (-not $markerText -or $markerText -ne $curManifest) {
            Write-Host "跳过全局技能 ${dst}：检测到手改、额外文件或同名外来技能，已保留。"
            return
        }
        $isUpdate = $true
        if ($DryRun) { Write-Host "[dry-run] 将更新受管全局技能：$dst"; return }
    } elseif ($DryRun) {
        Write-Host "[dry-run] 将安装全局技能：$dst"
        return
    }
    New-Item -ItemType Directory -Path $DstRoot -Force | Out-Null
    $stage = Join-Path $DstRoot (".$Name.staging-$PID")
    $backup = Join-Path $DstRoot (".$Name.old-$PID")
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue }
    try {
        Copy-Item -LiteralPath $SrcDir -Destination $stage -Recurse -Force -ErrorAction Stop
        Write-Utf8NoBom (Join-Path $stage ".aigit-managed") $srcManifest
        if ($isUpdate) {
            Move-Item -LiteralPath $dst -Destination $backup -Force -ErrorAction Stop
            try {
                Move-Item -LiteralPath $stage -Destination $dst -Force -ErrorAction Stop
            } catch {
                try { Move-Item -LiteralPath $backup -Destination $dst -Force -ErrorAction Stop } catch {}
                throw
            }
            Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue
            Write-Host "已更新全局技能：$dst"
        } else {
            Move-Item -LiteralPath $stage -Destination $dst -Force -ErrorAction Stop
            Write-Host "已安装全局技能：$dst"
        }
    } catch {
        if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
        [Console]::Error.WriteLine("警告：写入技能目录 $dst 失败（$($_.Exception.Message)），已保留原状。")
    }
}

function Install-Skills {
    param([string]$SkillsRoot)
    if ($NoInstallSkill) { Write-Host "已指定 -NoInstallSkill，跳过全局 AI 技能安装。"; return }
    if (-not (Test-Path -LiteralPath $SkillsRoot -PathType Container)) { return }
    $roots = @(Get-SkillTargetRoots)
    foreach ($skillDir in @(Get-ChildItem -LiteralPath $SkillsRoot -Directory -ErrorAction SilentlyContinue)) {
        if (-not (Test-Path -LiteralPath (Join-Path $skillDir.FullName "SKILL.md") -PathType Leaf)) { continue }
        foreach ($r in $roots) {
            if ($r) { Install-OneSkillTo $skillDir.FullName $r $skillDir.Name }
        }
    }
}

function Show-SkillsDryRunHint {
    if ($NoInstallSkill) { Write-Host "已指定 -NoInstallSkill，跳过全局 AI 技能安装。"; return }
    foreach ($r in @(Get-SkillTargetRoots)) {
        if ($r) { Write-Host "[dry-run] 若安装包包含 skills\，将同步全局技能到：$r" }
    }
}

function Download-ToFile {
    param([string]$Url, [string]$Dest, [string]$Step)
    if ($Url -match '^file://') {
        $uri = [System.Uri]$Url
        $localPath = $uri.LocalPath
        if (-not (Test-Path -LiteralPath $localPath -PathType Leaf)) {
            Fail-Step $Step "找不到文件：$localPath" "检查文件路径是否正确"
        }
        Copy-Item -LiteralPath $localPath -Destination $Dest -Force
        return
    }
    try {
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        } catch {}
        Invoke-WebRequest -Uri $Url -OutFile $Dest -UseBasicParsing
    } catch {
        Fail-Step $Step "下载失败：$Url（$($_.Exception.Message)）" "检查网络与 URL，或用 -From 指定本地 .zip 文件"
    }
}

if ($Help) { Show-Usage; exit 0 }
if ($Keep -lt 1) { Fail-Step "参数解析" "-Keep 至少为 1" "例如：-Keep 3" }

if (-not $InstallDir) {
    $InstallDir = if ($env:AIGIT_INSTALL_ROOT) { $env:AIGIT_INSTALL_ROOT } else { Join-Path $HOME ".local\aigit" }
}
$ReleaseDir = if ($env:AIGIT_RELEASE_DIR) { $env:AIGIT_RELEASE_DIR } else { Join-Path $HOME "aigit-releases" }
if ($ReleaseDir.Length -gt 1 -and $ReleaseDir -notmatch '^[A-Za-z]:[\\/]?$') { $ReleaseDir = $ReleaseDir.TrimEnd('\', '/') }
if (-not $BaseUrl -and $env:AIGIT_RELEASE_URL) { $BaseUrl = $env:AIGIT_RELEASE_URL }
$BaseUrl = $BaseUrl.TrimEnd('/')
$ReqVersion = Strip-LeadingV $Version
if ($ReqVersion) { Assert-ValidVersion $ReqVersion }

# 路径一：-Rollback
if ($Rollback) {
    if ($From -or $ReqVersion) {
        Fail-Step "参数解析" "-Rollback 不能与 -From 或 -Version 同时使用" "直接运行：release\install.ps1 -Rollback"
    }
    $cur = Get-CurrentVersion $InstallDir
    if (-not $cur) {
        Fail-Step "退回版本" "当前没有已安装的 aigit（$InstallDir\current 不存在）" "请先安装一个版本"
    }
    $hist = @(Read-History $InstallDir)
    [array]::Reverse($hist)
    $prev = ""
    foreach ($v in $hist) {
        if ($v -ne $cur -and (Test-InstalledVersion $InstallDir $v)) {
            $prev = $v
            break
        }
    }
    if (-not $prev) {
        Fail-Step "退回版本" "没有可退回的上一版本（当前版本：$cur）" "如需切换其他已装版本，请使用 -Version <版本号>"
    }
    if ($DryRun) {
        Write-Host "[dry-run] 将从版本 $cur 退回到上一版 $prev"; Switch-CurrentJunction $InstallDir $prev; Install-Skills (Join-Path (Join-Path $InstallDir $prev) "skills"); exit 0
    }
    $removedBins = @(Get-RemovedBins (Join-Path (Join-Path $InstallDir $cur) "bin") (Join-Path (Join-Path $InstallDir $prev) "bin"))
    Switch-CurrentJunction $InstallDir $prev
    $nextHist = @(Read-History $InstallDir | Where-Object { $_ -ne $cur -and (Test-InstalledVersion $InstallDir $_) })
    Write-History $InstallDir $nextHist
    Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills")
    Write-Host "已从 $cur 退回到 $prev（$InstallDir\current -> $prev）。"
    Write-RemovedBinsNotice $cur $prev $removedBins
    exit 0
}

# 路径二：仅指定 -Version 且该版本已安装
if (-not $From -and $ReqVersion -and -not $Force -and (Test-InstalledVersion $InstallDir $ReqVersion)) {
    $cur = Get-CurrentVersion $InstallDir
    if ($cur -eq $ReqVersion) { Write-Host "版本 $ReqVersion 已是当前版本，无需改动。"; Ensure-UserPath $InstallDir; Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills"); Write-NextSteps $InstallDir; exit 0 }
    if ($DryRun) {
        Write-Host "[dry-run] 版本 $ReqVersion 已安装在 $InstallDir\$ReqVersion，将直接切换（不重新下载）"
        Switch-CurrentJunction $InstallDir $ReqVersion; Ensure-UserPath $InstallDir; Install-Skills (Join-Path (Join-Path $InstallDir $ReqVersion) "skills"); exit 0
    }
    $removedBins = if ($cur) { @(Get-RemovedBins (Join-Path (Join-Path $InstallDir $cur) "bin") (Join-Path (Join-Path $InstallDir $ReqVersion) "bin")) } else { @() }
    Switch-CurrentJunction $InstallDir $ReqVersion
    Push-History $InstallDir $ReqVersion
    Ensure-UserPath $InstallDir
    Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills")
    Write-Host "已切换到已安装版本 $ReqVersion。"
    Write-RemovedBinsNotice $cur $ReqVersion $removedBins
    Write-NextSteps $InstallDir
    exit 0
}

# 路径三：从本机发行目录、指定本地压缩包或显式 URL 安装
if (-not $From) {
    if ($BaseUrl) {
        if (-not $ReqVersion) {
            Fail-Step "确定安装来源" "已指定下载基地址（$BaseUrl），但未指定版本号（-Version）" "从网络安装请加上 -Version <X.Y.Z>，或去掉 -BaseUrl / AIGIT_RELEASE_URL 从本机目录（$ReleaseDir）安装"
        }
        $From = "$BaseUrl/v$ReqVersion/aigit-$ReqVersion-$Target.zip"
    } elseif ($ReqVersion) {
        $From = Find-LocalVersionArchive $ReleaseDir $ReqVersion $Target
        if (-not $From) {
            $expectPath = Join-Path (Join-Path $ReleaseDir $ReqVersion) "aigit-$ReqVersion-$Target.zip"
            Fail-Step "查找本机发行包" "在 $ReleaseDir 下未找到版本 $ReqVersion（目标平台 $Target）的发行包（已查找 $expectPath）" "请先运行 release/package.sh --target $Target 打包，或用 -From 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / -BaseUrl 指定来源"
        }
    } else {
        if (-not (Test-Path -LiteralPath $ReleaseDir -PathType Container)) {
            Fail-Step "查找本机发行包" "本机发行目录不存在：$ReleaseDir（目标平台：$Target）" "请先运行 release/package.sh --target $Target 打包到 ~/aigit-releases/<版本>/，或用 -From 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / -BaseUrl 指定来源"
        }
        $best = Find-LatestLocalArchive $ReleaseDir $Target (Get-CurrentVersion $InstallDir)
        if ($null -eq $best) {
            Fail-Step "查找本机发行包" "在 $ReleaseDir 下未找到目标平台 $Target 的发行包（期望 <版本>\aigit-<版本>-$Target.zip）" "请先运行 release/package.sh --target $Target 打包，或用 -From 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / -BaseUrl 指定来源"
        }
        $ReqVersion = $best.Ver
        $From = $best.Path
        if (-not $From) {
            Write-Host "已装的版本 $ReqVersion 比 $ReleaseDir 里的发行包都新，无需改动。要换成其中某一版，请用 -Version 指定。"
            Ensure-UserPath $InstallDir
            if (-not $DryRun) { Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills") }
            exit 0
        }
        if (-not $DryRun) { Write-Host "在本机发行目录 $ReleaseDir 中找到最新版本 ${ReqVersion}：$From" }
    }
}

$shaSource = if ($Sha256) {
    "-Sha256 参数"
} elseif ($Sha256File) {
    $Sha256File
} else {
    $Sha256File = "$From.sha256"
    $Sha256File
}

$inferredVer = if ($ReqVersion) { $ReqVersion } else { Infer-VersionFromName $From }

if ($DryRun) {
    Write-Host "[dry-run] 安装计划："
    Write-Host "  来源：    $From"
    Write-Host "  SHA256：  $shaSource"
    Write-Host "  版本：    $(if ($inferredVer) { $inferredVer } else { '<解压后从 RELEASE.txt 读取>' })"
    Write-Host "  安装目录：$InstallDir\$(if ($inferredVer) { $inferredVer } else { '<版本>' })"
    if ($inferredVer) {
        $cur = Get-CurrentVersion $InstallDir
        if ($cur -eq $inferredVer -and -not $Force -and (Test-InstalledVersion $InstallDir $inferredVer)) {
            Write-Host "[dry-run] 版本 $inferredVer 已是当前版本，校完 SHA256 后无需覆盖。"
        } else {
            Switch-CurrentJunction $InstallDir $inferredVer
            Prune-OldVersions $InstallDir $inferredVer
        }
    } else {
        Write-Host "[dry-run] 将切换目录联接：$InstallDir\current -> <版本>"
    }
    Ensure-UserPath $InstallDir
    Show-SkillsDryRunHint
    exit 0
}

$tmpWork = Join-Path ([System.IO.Path]::GetTempPath()) ("aigit-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmpWork -Force | Out-Null
$stageParent = ""

try {
    # 1. 获取压缩包
    if (Test-IsUrl $From) {
        $archiveLocal = Join-Path $tmpWork "archive.zip"
        Write-Host "正在下载：$From"
        Download-ToFile $From $archiveLocal "下载压缩包"
    } else {
        if (-not (Test-Path -LiteralPath $From -PathType Leaf)) {
            Fail-Step "读取压缩包" "找不到本地压缩包：$From" "请检查路径是否正确"
        }
        $archiveLocal = (Resolve-Path -LiteralPath $From).Path
    }

    # 2. 核对 SHA256
    $expectHash = $Sha256.Trim().ToLowerInvariant()
    if (-not $expectHash) {
        $shaLocal = Join-Path $tmpWork "archive.sha256"
        if (Test-IsUrl $Sha256File) {
            Download-ToFile $Sha256File $shaLocal "获取 sha256"
        } else {
            if (-not (Test-Path -LiteralPath $Sha256File -PathType Leaf)) {
                Fail-Step "获取 sha256" "找不到校验文件：$Sha256File" "请把 .sha256 放在压缩包旁，或通过 -Sha256 / -Sha256File 指定"
            }
            Copy-Item -LiteralPath $Sha256File -Destination $shaLocal -Force
        }
        $firstLine = (Get-Content -LiteralPath $shaLocal | Where-Object { $_.Trim() -ne "" } | Select-Object -First 1)
        if ($firstLine) {
            $expectHash = ($firstLine.Trim() -split '\s+')[0].ToLowerInvariant()
        }
    }
    if ($expectHash -notmatch '^[0-9a-f]{64}$') {
        Fail-Step "解析 sha256" "期望的 SHA256 不是合法的 64 位十六进制：$expectHash" "检查校验文件内容"
    }
    $actualHash = (Get-FileHash -LiteralPath $archiveLocal -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectHash) {
        Fail-Step "核对 sha256" "校验不通过！期望：$expectHash，实际：$actualHash" "安装包可能已损坏或被篡改，已拒绝安装；请重新下载后重试"
    }
    Write-Host "SHA256 校验通过：$actualHash"

    # 3. 已知版本且已是当前版本时跳过解压
    if ($inferredVer) {
        Assert-ValidVersion $inferredVer
        $cur = Get-CurrentVersion $InstallDir
        if (-not $Force -and $cur -eq $inferredVer -and (Test-InstalledVersion $InstallDir $inferredVer)) {
            Write-Host "版本 $inferredVer 已是当前版本，无需改动。"
            Ensure-UserPath $InstallDir
            Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills")
            Write-NextSteps $InstallDir
            exit 0
        }
    }

    # 4. 解压到安装根目录下的临时目录并校验
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $stageParent = Join-Path $InstallDir (".staging-" + [System.Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $stageParent -Force | Out-Null
    try {
        Expand-Archive -LiteralPath $archiveLocal -DestinationPath $stageParent -Force
    } catch {
        Fail-Step "解压压缩包" "Expand-Archive 失败：$($_.Exception.Message)" "确认文件是合法的 .zip 压缩包"
    }

    $extractedRoot = ""
    if (Test-Path -LiteralPath (Join-Path $stageParent "bin") -PathType Container) {
        $extractedRoot = $stageParent
    } else {
        foreach ($d in (Get-ChildItem -LiteralPath $stageParent -Directory)) {
            if (Test-Path -LiteralPath (Join-Path $d.FullName "bin") -PathType Container) {
                $extractedRoot = $d.FullName
                break
            }
        }
    }
    if (-not $extractedRoot) {
        Fail-Step "校验压缩包内容" "压缩包内未找到 bin 目录" "确认这是 aigit Windows 发行包"
    }
    if (-not (Test-Path -LiteralPath (Join-Path (Join-Path $extractedRoot "bin") "aigit.exe") -PathType Leaf)) {
        Fail-Step "校验压缩包内容" "压缩包 bin 下缺少 aigit.exe" "确认这是 aigit Windows 发行包"
    }

    $finalVer = if ($inferredVer) {
        $inferredVer
    } else {
        Infer-VersionFromReleaseTxt (Join-Path $extractedRoot "RELEASE.txt")
    }
    Assert-ValidVersion $finalVer

    $cur = Get-CurrentVersion $InstallDir
    if (-not $Force -and $cur -eq $finalVer -and (Test-InstalledVersion $InstallDir $finalVer)) {
        Write-Host "版本 $finalVer 已是当前版本，无需改动。"
        Ensure-UserPath $InstallDir
        Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills")
        Write-NextSteps $InstallDir
        exit 0
    }

    $removedBins = @()
    $destDir = Join-Path $InstallDir $finalVer
    if (Test-Path -LiteralPath $destDir) {
        if ($Force) {
            $backup = Join-Path $InstallDir (".old-$finalVer-$PID")
            try {
                Move-Item -LiteralPath $destDir -Destination $backup -Force -ErrorAction Stop
            } catch {
                Fail-Step "写入版本目录" "无法挪开已装的 $destDir：$($_.Exception.Message)" "检查目录权限与文件占用"
            }
            try {
                Move-Item -LiteralPath $extractedRoot -Destination $destDir -Force -ErrorAction Stop
            } catch {
                # 新目录没放进去，$destDir 不存在：把旧的原样挪回来。
                try { Move-Item -LiteralPath $backup -Destination $destDir -Force -ErrorAction Stop } catch {}
                Fail-Step "写入版本目录" "无法将解压结果移到 $destDir：$($_.Exception.Message)" "检查目录权限与文件占用"
            }
            if ($cur -eq $finalVer) { $removedBins = @(Get-RemovedBins (Join-Path $backup "bin") (Join-Path $destDir "bin")) }
            Remove-OldBackup $backup
        } else {
            Write-Host "版本 $finalVer 目录已存在，直接切换过去。"
        }
    } else {
        Move-Item -LiteralPath $extractedRoot -Destination $destDir -Force
    }
    if ($cur -and $cur -ne $finalVer) { $removedBins = @(Get-RemovedBins (Join-Path (Join-Path $InstallDir $cur) "bin") (Join-Path $destDir "bin")) }

    # 5. 切换目录联接、记历史、清理旧版本、配置 PATH
    Switch-CurrentJunction $InstallDir $finalVer
    Push-History $InstallDir $finalVer
    Prune-OldVersions $InstallDir $finalVer
    Ensure-UserPath $InstallDir
    Install-Skills (Join-Path (Join-Path $InstallDir "current") "skills")

    Write-Host "已安装 aigit $finalVer 到 $destDir（current -> $finalVer）。"
    Write-RemovedBinsNotice $cur $finalVer $removedBins
    if (Test-Path -LiteralPath (Join-Path $destDir "hosts") -PathType Container) {
        Write-Host "各家宿主插件包位于：$InstallDir\current\hosts\"
    }
    Write-NextSteps $InstallDir
} finally {
    if ($tmpWork -and (Test-Path -LiteralPath $tmpWork)) { Remove-Item -LiteralPath $tmpWork -Recurse -Force -ErrorAction SilentlyContinue }
    if ($stageParent -and (Test-Path -LiteralPath $stageParent)) { Remove-Item -LiteralPath $stageParent -Recurse -Force -ErrorAction SilentlyContinue }
}
