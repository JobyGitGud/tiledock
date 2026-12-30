param(
    [string]$OutPath = "",
    [string]$IrDir = "",
    [switch]$GuiSubsystem,
    [switch]$SkipTests,
    [switch]$RunSnapshotDemo,
    [string]$SnapshotOutDir = ""
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$BloodRoot = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($OutPath)) {
    $OutPath = Join-Path (Join-Path $BloodRoot "dist") "tiledock.exe"
}

$OutParent = Split-Path -Parent $OutPath
if (-not [string]::IsNullOrWhiteSpace($OutParent)) {
    New-Item -ItemType Directory -Force -Path $OutParent | Out-Null
}

function Require-Tool {
    param([string]$Name)
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue
    if (-not $cmd) {
        throw "Required tool '$Name' was not found on PATH."
    }
    return $cmd.Source
}

if (-not [string]::IsNullOrWhiteSpace($IrDir)) {
    $clang = Require-Tool "clang"
    $irResolved = (Resolve-Path $IrDir).Path
    $shards = Get-ChildItem -Path $irResolved -Filter "*.ll" | Sort-Object Name
    if ($shards.Count -eq 0) {
        throw "No .ll IR shards found in $irResolved"
    }

    $objDir = Join-Path $irResolved ".obj"
    New-Item -ItemType Directory -Force -Path $objDir | Out-Null

    $objFiles = @()
    foreach ($shard in $shards) {
        $objPath = Join-Path $objDir ($shard.BaseName + ".obj")
        & $clang -c -O3 -march=x86-64-v3 -ffp-contract=off -Wno-override-module `
            -ffunction-sections -fdata-sections -fms-runtime-lib=dll `
            --target=x86_64-pc-windows-msvc $shard.FullName -o $objPath
        if ($LASTEXITCODE -ne 0) {
            throw "clang failed compiling $($shard.Name) (exit $LASTEXITCODE)"
        }
        $objFiles += $objPath
    }

    $rspPath = Join-Path $objDir "objects.rsp"
    $objFiles | ForEach-Object { '"' + ($_ -replace '\\', '/') + '"' } | Set-Content -Path $rspPath -Encoding ASCII

    $linkArgs = @(
        "-fms-runtime-lib=dll",
        "-fuse-ld=lld",
        "--target=x86_64-pc-windows-msvc",
        "-Wl,/Brepro",
        "-Wl,/NODEFAULTLIB:libcmt",
        "-Wl,/STACK:8388608",
        "-Wl,/OPT:REF",
        "-Wl,/OPT:SAFEICF"
    )
    if ($GuiSubsystem) {
        $linkArgs += "-Wl,/SUBSYSTEM:WINDOWS"
    }
    $linkArgs += @("-o", $OutPath, "@$rspPath")

    $resFile = Join-Path $irResolved "blood0.res"
    if (Test-Path $resFile) {
        $linkArgs += $resFile
    }

    $linkArgs += @(
        "-lkernel32",
        "-lsynchronization",
        "-lbcrypt",
        "-lws2_32",
        "-llegacy_stdio_definitions",
        "-lmsvcrt",
        "-lucrt",
        "-lvcruntime",
        "-luser32",
        "-lgdi32",
        "-ldwmapi",
        "-lshcore",
        "-lshell32",
        "-lole32",
        "-lwtsapi32",
        "-lwinmm"
    )

    & $clang @linkArgs
    if ($LASTEXITCODE -ne 0) {
        throw "clang link failed (exit $LASTEXITCODE)"
    }
} else {
    $blood = Require-Tool "blood"
    $null = Require-Tool "clang"

    Push-Location $BloodRoot
    try {
        & $blood check
        if ($LASTEXITCODE -ne 0) {
            throw "blood check failed (exit $LASTEXITCODE)"
        }

        if (-not $SkipTests) {
            & $blood test
            if ($LASTEXITCODE -ne 0) {
                throw "blood test failed (exit $LASTEXITCODE)"
            }

            & $blood lint
            if ($LASTEXITCODE -ne 0) {
                throw "blood lint failed (exit $LASTEXITCODE)"
            }
        }

        & $blood build tiledock.main --release -o $OutPath
        if ($LASTEXITCODE -ne 0) {
            throw "blood build tiledock.main failed (exit $LASTEXITCODE)"
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path $OutPath)) {
    throw "Expected output binary not found at $OutPath"
}

$binInfo = Get-Item $OutPath
Write-Host "Built TileDock Pure Blood executable: $($binInfo.FullName) ($($binInfo.Length) bytes)"

if ($RunSnapshotDemo) {
    if ([string]::IsNullOrWhiteSpace($SnapshotOutDir)) {
        $SnapshotOutDir = Join-Path (Join-Path $BloodRoot "dist") "snapshots-demo"
    }
    & $OutPath --version
    if ($LASTEXITCODE -ne 0) {
        throw "tiledock.exe --version failed (exit $LASTEXITCODE)"
    }
    & $OutPath --snapshot-demo $SnapshotOutDir
    if ($LASTEXITCODE -ne 0) {
        throw "tiledock.exe --snapshot-demo failed (exit $LASTEXITCODE)"
    }
    $pngs = Get-ChildItem -Path $SnapshotOutDir -Filter "*.png" | Sort-Object Name
    if ($pngs.Count -lt 5) {
        throw "Expected at least 5 PNG snapshots in $SnapshotOutDir, found $($pngs.Count)"
    }
    foreach ($png in $pngs) {
        Write-Host "Verified snapshot: $($png.Name) ($($png.Length) bytes)"
    }
}
