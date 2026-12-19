<#
.SYNOPSIS
    Compile PerfOverlay en release et crée l'archive prête à l'emploi
    dist\PerfOverlay-v<version>-win64.zip

.DESCRIPTION
    1. vérifie la présence de cargo (Rust) ;
    2. lance les tests puis `cargo build --release` ;
    3. assemble dist\PerfOverlay\ : perfoverlay.exe + config.toml (par défaut)
       + LISEZMOI.txt + outils\autoriser-fps.ps1 ;
    4. compresse en .zip (un dossier PerfOverlay\ à la racine), vérifie son
       contenu et affiche l'empreinte SHA-256.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\build_zip.ps1
.EXAMPLE
    .\scripts\build_zip.ps1 -SkipTests
#>
[CmdletBinding()]
param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [switch]$SkipTests,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "cargo introuvable. Installez Rust : https://rustup.rs (choisir la toolchain MSVC par défaut)."
    }

    $versionLine = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    $version = $versionLine.Matches[0].Groups[1].Value
    Write-Host "== PerfOverlay v$version ($Target) ==" -ForegroundColor Cyan

    if (-not $SkipBuild) {
        if (Get-Command rustup -ErrorAction SilentlyContinue) {
            rustup target add $Target | Out-Null
        }
        if (-not $SkipTests) {
            Write-Host "-- Tests" -ForegroundColor Cyan
            cargo test --release --target $Target
            if ($LASTEXITCODE -ne 0) { throw "Les tests ont échoué." }
        }
        Write-Host "-- Build release" -ForegroundColor Cyan
        cargo build --release --target $Target
        if ($LASTEXITCODE -ne 0) { throw "La compilation a échoué." }
    }

    $exe = Join-Path $root "target\$Target\release\perfoverlay.exe"
    if (-not (Test-Path $exe)) { throw "Binaire introuvable : $exe" }

    $dist  = Join-Path $root "dist"
    $stage = Join-Path $dist "PerfOverlay"
    if (Test-Path $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Path (Join-Path $stage "outils") -Force | Out-Null

    Copy-Item $exe                                  (Join-Path $stage "perfoverlay.exe")
    Copy-Item (Join-Path $root "config\default.toml") (Join-Path $stage "config.toml")
    Copy-Item (Join-Path $root "docs\LISEZMOI.txt")   (Join-Path $stage "LISEZMOI.txt")
    Copy-Item (Join-Path $root "tools\autoriser-fps.ps1") (Join-Path $stage "outils\autoriser-fps.ps1")
    Copy-Item (Join-Path $root "LICENSE")             (Join-Path $stage "LICENSE.txt")

    $zip = Join-Path $dist "PerfOverlay-v$version-win64.zip"
    if (Test-Path $zip) { Remove-Item -LiteralPath $zip -Force }
    # Le dossier lui-même est archivé : l'extraction donne PerfOverlay\...
    # au lieu d'éparpiller les fichiers dans Téléchargements.
    Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal

    # Vérification : l'archive contient bien tout le nécessaire pour un lancement direct.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $names = @($archive.Entries | ForEach-Object { $_.FullName.Replace('\', '/') })
        foreach ($required in @("PerfOverlay/perfoverlay.exe", "PerfOverlay/config.toml", "PerfOverlay/LISEZMOI.txt", "PerfOverlay/outils/autoriser-fps.ps1")) {
            if ($names -notcontains $required) { throw "Archive incomplète : $required manquant." }
        }
        $cfgEntry = $archive.Entries | Where-Object { $_.FullName.Replace('\', '/') -eq "PerfOverlay/config.toml" }
        if ($cfgEntry.Length -lt 100) { throw "config.toml vide dans l'archive." }
    }
    finally {
        $archive.Dispose()
    }

    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash
    "$hash  $(Split-Path -Leaf $zip)" | Set-Content -Path "$zip.sha256" -Encoding ascii

    $exeKo = [math]::Round((Get-Item $exe).Length / 1KB)
    $zipKo = [math]::Round((Get-Item $zip).Length / 1KB)
    Write-Host ""
    Write-Host "OK  $zip" -ForegroundColor Green
    Write-Host "    exe : $exeKo Ko   zip : $zipKo Ko"
    Write-Host "    SHA-256 : $hash"
}
finally {
    Pop-Location
}
