param(
    [string]$Version = "0.1.0",
    [ValidateSet("release", "dist")]
    [string]$Profile = "release"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Set-Location $RepoRoot

Write-Host "=== 1. Stopping running SignDrop instances (if any) ==="
Get-Process -Name 'signdrop-desktop','SignDrop' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

Write-Host "=== 2. Building signdrop-desktop ($Profile profile) ==="
if ($Profile -eq "dist") {
    cargo build --profile dist -p signdrop-desktop
    $ExeSource = Join-Path $RepoRoot "target\dist\signdrop-desktop.exe"
} else {
    cargo build --release -p signdrop-desktop
    $ExeSource = Join-Path $RepoRoot "target\release\signdrop-desktop.exe"
}
if ($LASTEXITCODE -ne 0) { throw "Cargo build failed!" }
if (-not (Test-Path $ExeSource)) { throw "Built binary not found at $ExeSource" }

Write-Host "=== 3. Locating offline PP-OCRv6 Tiny model weights ==="
$ModelCandidates = @(
    (Join-Path $RepoRoot "assets\models"),
    "$env:LOCALAPPDATA\signdrop\SignDrop\data\models",
    "$env:LOCALAPPDATA\rusto\models",
    "$env:USERPROFILE\.cache\rusto\models"
)
$ModelDir = $null
foreach ($cand in $ModelCandidates) {
    if ((Test-Path (Join-Path $cand "ppocrv6_tiny_fp16_det.mnn")) -and
        (Test-Path (Join-Path $cand "ppocrv6_tiny_fp16_rec.mnn")) -and
        (Test-Path (Join-Path $cand "ppocrv6_dict.txt"))) {
        $ModelDir = $cand
        break
    }
}
if (-not $ModelDir) {
    throw "Offline PP-OCRv6 Tiny model files not found! Run the app once or place models in assets\models."
}
Write-Host "Using offline models from: $ModelDir"

$DistDir = Join-Path $RepoRoot "dist"
$StagingDir = Join-Path $DistDir "staging"
$PortableDir = Join-Path $DistDir "SignDrop-v$Version-windows-x86_64-portable"

if (Test-Path $StagingDir) { Remove-Item -Recurse -Force $StagingDir }
if (Test-Path $PortableDir) { Remove-Item -Recurse -Force $PortableDir }
New-Item -ItemType Directory -Force -Path (Join-Path $StagingDir "models"), (Join-Path $PortableDir "models") | Out-Null

# Stage binary + models + license
Copy-Item $ExeSource (Join-Path $StagingDir "SignDrop.exe")
Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StagingDir "LICENSE")
foreach ($f in @("ppocrv6_tiny_fp16_det.mnn", "ppocrv6_tiny_fp16_rec.mnn", "ppocrv6_dict.txt")) {
    Copy-Item (Join-Path $ModelDir $f) (Join-Path $StagingDir "models\$f")
}

Write-Host "=== 4. Building Portable ZIP ==="
Copy-Item (Join-Path $StagingDir "*") $PortableDir -Recurse -Force
Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $PortableDir "README.md")
Set-Content -Path (Join-Path $PortableDir "portable.marker") -Value "Portable mode enabled: data stored in ./data/" -Encoding UTF8

$PortableZip = Join-Path $DistDir "SignDrop-v$Version-windows-x86_64-portable.zip"
if (Test-Path $PortableZip) { Remove-Item -Force $PortableZip }
Compress-Archive -Path "$PortableDir\*" -DestinationPath $PortableZip -CompressionLevel Optimal
Write-Host "Created: $PortableZip"

Write-Host "=== 5. Building Windows Setup Installer (Inno Setup 6) ==="
$IsccPaths = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    "C:\Program Files\Inno Setup 6\ISCC.exe"
)
$Iscc = $IsccPaths | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $Iscc) {
    $cmd = Get-Command iscc -ErrorAction SilentlyContinue
    if ($cmd) { $Iscc = $cmd.Source }
}
if (-not $Iscc) { throw "Inno Setup 6 (ISCC.exe) not found!" }

& $Iscc "/DMyAppVersion=$Version" "/DStagingDir=$StagingDir" "/DOutputDir=$DistDir" (Join-Path $RepoRoot "packaging\windows\signdrop.iss")
if ($LASTEXITCODE -ne 0) { throw "ISCC installer build failed!" }

$SetupExe = Join-Path $DistDir "SignDrop-v$Version-windows-x86_64-setup.exe"

Write-Host "=== 6. Generating SHA256SUMS.txt ==="
$Artifacts = @($SetupExe, $PortableZip)
$SumLines = foreach ($art in $Artifacts) {
    $h = (Get-FileHash -Path $art -Algorithm SHA256).Hash.ToLowerInvariant()
    $name = Split-Path $art -Leaf
    "$h  $name"
}
$ShaFile = Join-Path $DistDir "SHA256SUMS.txt"
[System.IO.File]::WriteAllLines($ShaFile, $SumLines, (New-Object System.Text.UTF8Encoding($false)))

Write-Host "`n=== Release Artifacts Ready ==="
Get-Item $SetupExe, $PortableZip, $ShaFile | Select-Object Name, @{N='SizeMB';E={[math]::Round($_.Length/1MB,2)}}, LastWriteTime | Format-Table -AutoSize
Get-Content $ShaFile
