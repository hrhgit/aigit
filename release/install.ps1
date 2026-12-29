# aigit Windows 薄引导安装脚本（PowerShell 5.1 / 7+）。
#
# 只做三件事：找包并核对 SHA256、解压出 core\bin\aigit.exe 交给 `aigit plugins apply`（或 rollback）、
# 以及把统一稳定入口目录 `~/.local/aigit/bin` 写入用户 PATH。

[CmdletBinding()]
param(
    [Alias("Archive")][string]$From = "",
    [string]$Version = "",
    [string]$Set = "",
    [switch]$Rollback,
    [string]$BaseUrl = "",
    [string]$Target = "x86_64-pc-windows-gnu",
    [string]$Sha256 = "",
    [string]$Sha256File = "",
    [string]$InstallDir = "",
    [switch]$NoModifyPath,
    [switch]$NoInstallSkill,
    [switch]$Force,
    [switch]$DryRun,
    [Alias("h")][switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Fail-Step {
    param([string]$Step, [string]$Reason, [string]$Hint = "")
    [Console]::Error.WriteLine("安装失败（步骤：$Step）：$Reason")
    if ($Hint) { [Console]::Error.WriteLine("建议：$Hint") }
    exit 1
}

function Show-Usage {
    @"
用法：
  install.ps1 [参数]

默认从本机发行目录（`$env:AIGIT_RELEASE_DIR 或 ~\aigit-releases）找本机平台的最新版本安装或升级。
仅在显式指定 -BaseUrl 或环境变量 AIGIT_RELEASE_URL 时才从网络下载。

参数：
  -From <路径或URL>      指定安装包（.zip），默认校对同路径的 .sha256
  -Version <X.Y.Z>       安装指定版本（本机目录或 -BaseUrl 下查找）
  -Set <default|multi|all> 选择清单组合（默认 default）
  -Rollback              委托 `aigit plugins rollback` 整批退回上一次事务
  -BaseUrl <URL>         显式指定下载基地址（须配合 -Version；也可用 AIGIT_RELEASE_URL）
  -Target <triple>       目标平台（默认 x86_64-pc-windows-gnu）
  -Sha256 <hex>          直接指定 64 位期望 SHA256
  -Sha256File <路径>     指定 .sha256 校验文件
  -InstallDir <目录>     安装根目录（默认 `$env:AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
  -NoModifyPath          不修改用户 PATH
  -NoInstallSkill        不同步全局 AI 技能（SKILL.md）
  -Force                 允许同版本重装或降级
  -DryRun                仅预演安装计划，不改任何文件
  -Help                  显示帮助
"@ | Write-Host
}

function Test-IsUrl {
    param([string]$Value)
    return $Value -match '^(https?|file)://'
}

function Strip-LeadingV {
    param([string]$Ver)
    if ($Ver.StartsWith("v") -or $Ver.StartsWith("V")) { return $Ver.Substring(1) }
    return $Ver
}

function Assert-ValidVersion {
    param([string]$Ver)
    if (-not $Ver -or $Ver -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$') {
        Fail-Step "校验版本号" "版本号不符合 SemVer 格式：$Ver" "版本号应形如 0.4.0"
    }
}

function Infer-VersionFromName {
    param([string]$PathOrUrl)
    $name = [System.IO.Path]::GetFileName($PathOrUrl)
    if ($name -match '^aigit-(.+)-(x86_64-pc-windows-gnu|x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-apple-darwin|aarch64-apple-darwin)\.zip$') {
        return $Matches[1]
    }
    return ""
}

function Compare-SemVer {
    param([string]$A, [string]$B)
    $aNoBuild = ($A -split '\+', 2)[0]
    $bNoBuild = ($B -split '\+', 2)[0]
    $aParts = $aNoBuild -split '-', 2
    $bParts = $bNoBuild -split '-', 2
    $aCore = $aParts[0] -split '\.'
    $bCore = $bParts[0] -split '\.'
    for ($i = 0; $i -lt 3; $i++) {
        $d = [int]$aCore[$i] - [int]$bCore[$i]
        if ($d -ne 0) { return [Math]::Sign($d) }
    }
    $aPre = if ($aParts.Length -gt 1) { $aParts[1] } else { "" }
    $bPre = if ($bParts.Length -gt 1) { $bParts[1] } else { "" }
    if ($aPre -eq "" -and $bPre -eq "") { return 0 }
    if ($aPre -eq "") { return 1 }
    if ($bPre -eq "") { return -1 }
    $pa = $aPre -split '\.'
    $pb = $bPre -split '\.'
    $n = [Math]::Min($pa.Length, $pb.Length)
    for ($i = 0; $i -lt $n; $i++) {
        if ($pa[$i] -eq $pb[$i]) { continue }
        $da = $pa[$i] -match '^[0-9]+$'
        $db = $pb[$i] -match '^[0-9]+$'
        if ($da -and $db) { return [Math]::Sign([long]$pa[$i] - [long]$pb[$i]) }
        if ($da -ne $db) { if ($da) { return -1 } else { return 1 } }
        return [Math]::Sign([string]::CompareOrdinal($pa[$i], $pb[$i]))
    }
    return [Math]::Sign($pa.Length - $pb.Length)
}

function Get-CurrentCoreVersion {
    param([string]$Root)
    $p = Join-Path (Join-Path $Root "core") "current.json"
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { return "" }
    try {
        $obj = Get-Content -LiteralPath $p -Raw | ConvertFrom-Json
        if ($obj.history -and $obj.history.Count -gt 0) {
            return [string]$obj.history[$obj.history.Count - 1]
        }
    } catch {}
    return ""
}

function Find-LocalVersionArchive {
    param([string]$RelDir, [string]$Ver, [string]$Tgt)
    $cand = Join-Path (Join-Path $RelDir $Ver) "aigit-$Ver-$Tgt.zip"
    if (Test-Path -LiteralPath $cand -PathType Leaf) { return $cand }
    return ""
}

function Find-LatestLocalArchive {
    param([string]$RelDir, [string]$Tgt, [string]$CurVer)
    $bestVer = ""
    $bestPath = ""
    foreach ($d in @(Get-ChildItem -LiteralPath $RelDir -Directory -ErrorAction SilentlyContinue)) {
        if ($d.Name -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$') { continue }
        $cand = Join-Path $d.FullName "aigit-$($d.Name)-$Tgt.zip"
        if (-not (Test-Path -LiteralPath $cand -PathType Leaf)) { continue }
        if (-not $bestVer -or (Compare-SemVer $d.Name $bestVer) -gt 0) {
            $bestVer = $d.Name
            $bestPath = $cand
        }
    }
    if (-not $bestVer) { return $null }
    if ($CurVer -and (Compare-SemVer $CurVer $bestVer) -gt 0) {
        return @{ Ver = $CurVer; Path = "" }
    }
    return @{ Ver = $bestVer; Path = $bestPath }
}

function Ensure-UserPath {
    param([string]$Root)
    $binDir = Join-Path $Root "bin"
    if ($NoModifyPath) {
        Write-Host "已指定 -NoModifyPath，跳过修改用户 PATH。请手动将 $binDir 加入 PATH。"
        return
    }
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = @()
    if ($userPath) { $parts = @($userPath -split ';' | Where-Object { $_ -ne "" }) }
    $exists = $parts | Where-Object { $_.TrimEnd('\') -ieq $binDir.TrimEnd('\') }
    if ($exists) {
        if ($DryRun) { Write-Host "[dry-run] 用户 PATH 已包含 $binDir，无需修改" }
        return
    }
    if ($DryRun) {
        Write-Host "[dry-run] 将把 $binDir 添加到用户 PATH"
        return
    }
    $newPath = (@($binDir) + $parts) -join ';'
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    Write-Host "已将 $binDir 添加到用户 PATH（新开终端生效）。"
}

function Download-ToFile {
    param([string]$Url, [string]$Dest, [string]$Step)
    if ($Url -match '^file://') {
        $localPath = ([System.Uri]$Url).LocalPath
        if (-not (Test-Path -LiteralPath $localPath -PathType Leaf)) {
            Fail-Step $Step "找不到文件：$localPath" "检查文件路径是否正确"
        }
        Copy-Item -LiteralPath $localPath -Destination $Dest -Force
        return
    }
    try {
        try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}
        Invoke-WebRequest -Uri $Url -OutFile $Dest -UseBasicParsing
    } catch {
        Fail-Step $Step "下载失败：$Url（$($_.Exception.Message)）" "检查网络与 URL，或用 -From 指定本地 .zip 文件"
    }
}

if ($Help) { Show-Usage; exit 0 }

if (-not $InstallDir) {
    $InstallDir = if ($env:AIGIT_INSTALL_ROOT) { $env:AIGIT_INSTALL_ROOT } else { Join-Path $HOME ".local\aigit" }
}
$ReleaseDir = if ($env:AIGIT_RELEASE_DIR) { $env:AIGIT_RELEASE_DIR } else { Join-Path $HOME "aigit-releases" }
if ($ReleaseDir.Length -gt 1 -and $ReleaseDir -notmatch '^[A-Za-z]:[\\/]?$') { $ReleaseDir = $ReleaseDir.TrimEnd('\', '/') }
if (-not $BaseUrl -and $env:AIGIT_RELEASE_URL) { $BaseUrl = $env:AIGIT_RELEASE_URL }
$BaseUrl = $BaseUrl.TrimEnd('/')
$ReqVersion = Strip-LeadingV $Version
$ExplicitVersion = [bool]$ReqVersion
if ($ReqVersion) { Assert-ValidVersion $ReqVersion }

# 路径一：-Rollback 委托给底座 `aigit plugins rollback`
if ($Rollback) {
    if ($From -or $ReqVersion) {
        Fail-Step "参数解析" "-Rollback 不能与 -From 或 -Version 同时使用" "直接运行：release\install.ps1 -Rollback"
    }
    $aigitBin = Join-Path (Join-Path $InstallDir "bin") "aigit.exe"
    if (-not (Test-Path -LiteralPath $aigitBin -PathType Leaf)) {
        Fail-Step "退回版本" "当前没有已安装的 aigit（$aigitBin 不存在）" "请先安装一个版本"
    }
    $rbArgs = @("plugins", "rollback", "--install-dir", $InstallDir)
    if ($DryRun) { $rbArgs += "--dry-run" }
    # 从当前版本目录运行，允许 Windows 替换稳定入口。
    $current = Get-CurrentCoreVersion $InstallDir
    if (-not $current) { Fail-Step "退回版本" "未找到激活的 core 版本" }
    Assert-ValidVersion $current
    $program = Join-Path $InstallDir "core\$current\bin\aigit.exe"
    & $program @rbArgs
    exit $LASTEXITCODE
}

# 路径二：确定发行包来源
if (-not $From) {
    if ($BaseUrl) {
        if (-not $ReqVersion) {
            Fail-Step "确定安装来源" "已指定下载基地址（$BaseUrl），但未指定版本号（-Version）" "从网络安装请加上 -Version <X.Y.Z>"
        }
        $From = "$BaseUrl/v$ReqVersion/aigit-$ReqVersion-$Target.zip"
    } elseif ($ReqVersion) {
        $From = Find-LocalVersionArchive $ReleaseDir $ReqVersion $Target
        if (-not $From) {
            Fail-Step "查找本机发行包" "在 $ReleaseDir 下未找到版本 $ReqVersion（目标平台 $Target）的发行包" "请先运行 release/package.sh --target $Target 打包，或用 -From 指定路径"
        }
    } else {
        if (-not (Test-Path -LiteralPath $ReleaseDir -PathType Container)) {
            Fail-Step "查找本机发行包" "本机发行目录不存在：$ReleaseDir" "请先运行 release/package.sh --target $Target 打包，或用 -From 指定路径"
        }
        $best = Find-LatestLocalArchive $ReleaseDir $Target (Get-CurrentCoreVersion $InstallDir)
        if ($null -eq $best) {
            Fail-Step "查找本机发行包" "在 $ReleaseDir 下未找到目标平台 $Target 的发行包" "请先运行 release/package.sh --target $Target 打包，或用 -From 指定路径"
        }
        $ReqVersion = $best.Ver
        $From = $best.Path
        if (-not $From) {
            Write-Host "已装的版本 $ReqVersion 比 $ReleaseDir 里的发行包都新，无需改动。要换成其中某一版，请用 -Version 指定。"
            Ensure-UserPath $InstallDir
            exit 0
        }
        if (-not $DryRun) { Write-Host "在本机发行目录 $ReleaseDir 中找到最新版本 ${ReqVersion}：$From" }
    }
}

$shaSource = if ($Sha256) { "-Sha256 参数" } elseif ($Sha256File) { $Sha256File } else { $Sha256File = "$From.sha256"; $Sha256File }
$inferredVer = if ($ReqVersion) { $ReqVersion } else { Infer-VersionFromName $From }

if ($DryRun) {
    Write-Host "[dry-run] 安装计划："
    Write-Host "  来源：    $From"
    Write-Host "  SHA256：  $shaSource"
    Write-Host "  版本：    $(if ($inferredVer) { $inferredVer } else { '<解压后从 release.json 读取>' })"
    Write-Host "  底座目录：$InstallDir（入口：$InstallDir\bin）"
    Ensure-UserPath $InstallDir
    exit 0
}

$tmpWork = Join-Path ([System.IO.Path]::GetTempPath()) ("aigit-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmpWork -Force | Out-Null

try {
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
        if ($firstLine) { $expectHash = ($firstLine.Trim() -split '\s+')[0].ToLowerInvariant() }
    }
    if ($expectHash -notmatch '^[0-9a-f]{64}$') {
        Fail-Step "解析 sha256" "期望的 SHA256 不是合法的 64 位十六进制：$expectHash" "检查校验文件内容"
    }
    $actualHash = (Get-FileHash -LiteralPath $archiveLocal -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectHash) {
        Fail-Step "核对 sha256" "校验不通过！期望：$expectHash，实际：$actualHash" "安装包可能已损坏或被篡改，已拒绝安装"
    }
    Write-Host "SHA256 校验通过：$actualHash"

    $extractDir = Join-Path $tmpWork "extract"
    New-Item -ItemType Directory -Path $extractDir -Force | Out-Null
    Expand-Archive -LiteralPath $archiveLocal -DestinationPath $extractDir -Force

    $extractedRoot = ""
    if (Test-Path -LiteralPath (Join-Path $extractDir "release.json") -PathType Leaf) {
        $extractedRoot = $extractDir
    } else {
        foreach ($d in (Get-ChildItem -LiteralPath $extractDir -Directory)) {
            if (Test-Path -LiteralPath (Join-Path $d.FullName "release.json") -PathType Leaf) {
                $extractedRoot = $d.FullName
                break
            }
        }
    }
    if (-not $extractedRoot) {
        Fail-Step "校验压缩包内容" "压缩包缺少 release.json（旧格式安装包不受支持，已保留现有安装）" "请使用新版 release/package.sh 生成的统一发行包"
    }
    $bootstrap = Join-Path (Join-Path $extractedRoot "core\bin") "aigit.exe"
    if (-not (Test-Path -LiteralPath $bootstrap -PathType Leaf)) {
        Fail-Step "校验压缩包内容" "压缩包缺少 core\bin\aigit.exe" "确认这是完整的 aigit Windows 发行包"
    }

    $applyArgs = @("plugins", "apply", "--from", $extractedRoot, "--install-dir", $InstallDir)
    if ($Set) { $applyArgs += @("--set", $Set) }
    if ($Force -or $ExplicitVersion) { $applyArgs += "--force" }
    if ($NoInstallSkill) { $applyArgs += "--no-skills" }
    & $bootstrap @applyArgs
    $applyCode = $LASTEXITCODE
    if ($applyCode -notin 0, 3) {
        Fail-Step "应用发行包" "aigit plugins apply 执行失败（退出码 $LASTEXITCODE）" "查看上方错误并核对安装包完整性"
    }

    Ensure-UserPath $InstallDir
    if ($applyCode -eq 3) { exit 3 }
    Write-Host "下一步：在目标仓库目录里运行 aigit setup。"
} finally {
    if ($tmpWork -and (Test-Path -LiteralPath $tmpWork)) { Remove-Item -LiteralPath $tmpWork -Recurse -Force -ErrorAction SilentlyContinue }
}
