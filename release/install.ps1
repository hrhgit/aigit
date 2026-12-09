<#
.SYNOPSIS
    aigit 安装、升级与退回脚本（Windows PowerShell）。
.DESCRIPTION
    将 aigit 安装到 ~/.local/aigit/<版本>/，用目录联接（Junction，无需管理员权限）把
    ~/.local/aigit/current 指向当前版本。升级、切版本与退回均通过重跑本脚本完成。
    默认下载地址为占位值，发布仓库与公开策略确定后可通过 AIGIT_RELEASE_URL 或修改此处更新。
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
    [switch]$Force,
    [switch]$DryRun,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# 占位默认下载地址（待负责人确定最终托管位置）
$DefaultBaseUrl = "https://github.com/hrhgit/aigit/releases/download"

function Show-Usage {
    @"
用法：powershell -ExecutionPolicy Bypass -File release\install.ps1 [参数] [本地压缩包路径或 URL]

参数：
  -From, -Archive <路径|URL>   指定本地 .zip 路径或完整下载地址
  -Version <X.Y.Z>             安装或切换到指定版本（已装过则直接切换）
  -Rollback                    退回上一版（不删除当前版本）
  -BaseUrl <URL>               下载基地址（默认读 AIGIT_RELEASE_URL 或内置占位地址）
  -Target <triple>             目标平台（默认 x86_64-pc-windows-gnu）
  -Sha256 <hex>                显式指定期望的 SHA256（64 位十六进制）
  -Sha256File <路径|URL>       显式指定 .sha256 文件路径或 URL（默认同路径加 .sha256）
  -Keep <N>                    最多保留最近 N 个版本（默认 3）
  -InstallDir <目录>           安装根目录（默认 AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
  -NoModifyPath                不修改 Windows 用户 PATH
  -Force                       即使同一版本已装好也重新安装
  -DryRun                      只打印将要执行的步骤，不改动磁盘或 PATH
  -Help                        显示本说明
"@ | Write-Output
}

function Fail-Step {
    param(
        [string]$Step,
        [string]$Reason,
        [string]$Hint = ""
    )
    [Console]::Error.WriteLine("安装失败（步骤：$Step）：$Reason")
    if ($Hint) {
        [Console]::Error.WriteLine("建议：$Hint")
    }
    exit 1
}

function Test-IsUrl {
    param([string]$Value)
    return $Value -match '^(https?|file)://'
}

function Assert-ValidVersion {
    param([string]$Ver)
    if (-not $Ver) {
        Fail-Step "检查版本号" "版本号为空" "请通过 -Version <X.Y.Z> 指定版本号"
    }
    if ($Ver -match '^\.' -or $Ver -match '[/\\\s]' -or $Ver -like '*..*' -or $Ver -eq 'current') {
        Fail-Step "检查版本号" "版本号不合法：$Ver" "版本号应类似 0.1.0，不能包含路径分隔符或空格"
    }
}

function Get-CurrentVersion {
    param([string]$Root)
    $cur = Join-Path $Root "current"
    if (-not (Test-Path -LiteralPath $cur)) {
        return ""
    }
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
    $exe = Join-Path (Join-Path (Join-Path $Root $Ver) "bin") "aigit.exe"
    return (Test-Path -LiteralPath $exe -PathType Leaf)
}

function Infer-VersionFromName {
    param([string]$PathOrUrl)
    $name = [System.IO.Path]::GetFileName($PathOrUrl)
    if ($name -match '\.zip$') {
        $name = $name.Substring(0, $name.Length - 4)
    }
    if (-not $name.StartsWith("aigit-")) {
        return ""
    }
    $name = $name.Substring(6)
    foreach ($suffix in @(
        "-x86_64-pc-windows-gnu", "-x86_64-pc-windows-msvc", "-aarch64-pc-windows-msvc",
        "-x86_64-unknown-linux-gnu", "-aarch64-unknown-linux-gnu"
    )) {
        if ($name.EndsWith($suffix)) {
            $name = $name.Substring(0, $name.Length - $suffix.Length)
            break
        }
    }
    return $name.TrimStart('v')
}

function Infer-VersionFromReleaseTxt {
    param([string]$FilePath)
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        return ""
    }
    $first = (Get-Content -LiteralPath $FilePath -TotalCount 1)
    if ($first -match '^aigit\s+v?(\S+)') {
        return $Matches[1]
    }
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

function Read-History {
    param([string]$Root)
    $histFile = Join-Path $Root ".history"
    if (-not (Test-Path -LiteralPath $histFile -PathType Leaf)) {
        return @()
    }
    $lines = Get-Content -LiteralPath $histFile | Where-Object { $_.Trim() -ne "" }
    return @($lines)
}

function Write-History {
    param([string]$Root, [string[]]$Items)
    $histFile = Join-Path $Root ".history"
    $tmpFile = Join-Path $Root ".history.tmp.$PID"
    Set-Content -LiteralPath $tmpFile -Value ($Items -join "`n") -Encoding UTF8
    Move-Item -LiteralPath $tmpFile -Destination $histFile -Force
}

function Push-History {
    param([string]$Root, [string]$Ver)
    $existing = @(Read-History $Root | Where-Object { $_ -ne $Ver -and (Test-InstalledVersion $Root $_) })
    $existing += $Ver
    Write-History $Root $existing
}

function Prune-OldVersions {
    param([string]$Root, [string]$CurrentVer)
    $ordered = New-Object System.Collections.Generic.List[string]
    $addUnique = {
        param([string]$v)
        if ($v -and -not $ordered.Contains($v)) {
            $ordered.Add($v)
        }
    }
    & $addUnique $CurrentVer
    $hist = @(Read-History $Root)
    [array]::Reverse($hist)
    foreach ($v in $hist) {
        if (Test-InstalledVersion $Root $v) {
            & $addUnique $v
        }
    }
    if (Test-Path -LiteralPath $Root) {
        Get-ChildItem -LiteralPath $Root -Directory | Sort-Object LastWriteTimeUtc -Descending | ForEach-Object {
            if ($_.Name -ne "current" -and -not $_.Name.StartsWith(".") -and (Test-InstalledVersion $Root $_.Name)) {
                & $addUnique $_.Name
            }
        }
    }

    for ($i = $Keep; $i -lt $ordered.Count; $i++) {
        $oldVer = $ordered[$i]
        $oldDir = Join-Path $Root $oldVer
        if ($DryRun) {
            Write-Host "[dry-run] 将清理旧版本：$oldDir（保留最近 $Keep 个版本）"
        } else {
            Write-Host "清理旧版本：$oldDir（保留最近 $Keep 个版本）"
            Remove-Item -LiteralPath $oldDir -Recurse -Force
        }
    }

    if (-not $DryRun) {
        $kept = @(Read-History $Root | Where-Object { Test-InstalledVersion $Root $_ })
        if ($kept.Count -gt 0) {
            Write-History $Root $kept
        }
    }
}

function Ensure-UserPath {
    param([string]$Root)
    $binDir = Join-Path (Join-Path $Root "current") "bin"
    if ($NoModifyPath) {
        Write-Host "已指定 -NoModifyPath，未修改用户 PATH。"
        Write-Host "如需加入 PATH，请手动添加目录：$binDir"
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
    Write-Host "新开终端后生效；当前 PowerShell 可立即执行：`$env:PATH = `"$binDir;`$env:PATH`""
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

if ($Help) {
    Show-Usage
    exit 0
}

if ($Keep -lt 1) {
    Fail-Step "参数解析" "-Keep 至少为 1" "例如：-Keep 3"
}

if (-not $InstallDir) {
    if ($env:AIGIT_INSTALL_ROOT) {
        $InstallDir = $env:AIGIT_INSTALL_ROOT
    } else {
        $InstallDir = Join-Path $HOME ".local\aigit"
    }
}
if (-not $BaseUrl) {
    $BaseUrl = if ($env:AIGIT_RELEASE_URL) { $env:AIGIT_RELEASE_URL } else { $DefaultBaseUrl }
}
$BaseUrl = $BaseUrl.TrimEnd('/')
$ReqVersion = $Version.TrimStart('v')
if ($ReqVersion) {
    Assert-ValidVersion $ReqVersion
}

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
        Write-Host "[dry-run] 将从版本 $cur 退回到上一版 $prev"
        Switch-CurrentJunction $InstallDir $prev
        exit 0
    }
    Switch-CurrentJunction $InstallDir $prev
    $nextHist = @(Read-History $InstallDir | Where-Object { $_ -ne $cur -and (Test-InstalledVersion $InstallDir $_) })
    Write-History $InstallDir $nextHist
    Write-Host "已从 $cur 退回到 $prev（$InstallDir\current -> $prev）。"
    exit 0
}

# 路径二：仅指定 -Version 且该版本已安装
if (-not $From -and $ReqVersion -and -not $Force -and (Test-InstalledVersion $InstallDir $ReqVersion)) {
    $cur = Get-CurrentVersion $InstallDir
    if ($cur -eq $ReqVersion) {
        Write-Host "版本 $ReqVersion 已是当前版本，无需改动。"
        Ensure-UserPath $InstallDir
        exit 0
    }
    if ($DryRun) {
        Write-Host "[dry-run] 版本 $ReqVersion 已安装在 $InstallDir\$ReqVersion，将直接切换（不重新下载）"
        Switch-CurrentJunction $InstallDir $ReqVersion
        Ensure-UserPath $InstallDir
        exit 0
    }
    Switch-CurrentJunction $InstallDir $ReqVersion
    Push-History $InstallDir $ReqVersion
    Ensure-UserPath $InstallDir
    Write-Host "已切换到已安装版本 $ReqVersion。"
    exit 0
}

# 路径三：从本地压缩包或 URL 安装
if (-not $From) {
    if (-not $ReqVersion) {
        Fail-Step "确定安装来源" "未指定压缩包路径（-From）也未指定版本号（-Version）" "请运行 -From <zip路径> 或 -Version <版本号>（默认地址为占位值 $DefaultBaseUrl，可用 -BaseUrl / AIGIT_RELEASE_URL 指定）"
    }
    $From = "$BaseUrl/v$ReqVersion/aigit-$ReqVersion-$Target.zip"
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
        exit 0
    }

    $destDir = Join-Path $InstallDir $finalVer
    if (Test-Path -LiteralPath $destDir) {
        if ($Force) {
            $backup = Join-Path $InstallDir (".old-$finalVer-$PID")
            Move-Item -LiteralPath $destDir -Destination $backup -Force
            try {
                Move-Item -LiteralPath $extractedRoot -Destination $destDir -Force
                Remove-Item -LiteralPath $backup -Recurse -Force
            } catch {
                try { Move-Item -LiteralPath $backup -Destination $destDir -Force } catch {}
                Fail-Step "写入版本目录" "无法将解压结果移到 $destDir：$($_.Exception.Message)" "检查目录权限与文件占用"
            }
        } else {
            Write-Host "版本 $finalVer 目录已存在，直接切换过去。"
        }
    } else {
        Move-Item -LiteralPath $extractedRoot -Destination $destDir -Force
    }

    # 5. 切换目录联接、记历史、清理旧版本、配置 PATH
    Switch-CurrentJunction $InstallDir $finalVer
    Push-History $InstallDir $finalVer
    Prune-OldVersions $InstallDir $finalVer
    Ensure-UserPath $InstallDir

    Write-Host "已安装 aigit $finalVer 到 $destDir（current -> $finalVer）。"
    if (Test-Path -LiteralPath (Join-Path $destDir "hosts") -PathType Container) {
        Write-Host "各家宿主插件包位于：$InstallDir\current\hosts\"
    }
} finally {
    if ($tmpWork -and (Test-Path -LiteralPath $tmpWork)) {
        Remove-Item -LiteralPath $tmpWork -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($stageParent -and (Test-Path -LiteralPath $stageParent)) {
        Remove-Item -LiteralPath $stageParent -Recurse -Force -ErrorAction SilentlyContinue
    }
}
