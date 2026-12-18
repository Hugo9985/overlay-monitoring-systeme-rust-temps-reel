<#
.SYNOPSIS
    Autorise la capture des FPS sans lancer PerfOverlay en administrateur.

.DESCRIPTION
    Ajoute le compte courant au groupe local « Utilisateurs du journal de
    performances » (SID S-1-5-32-559, nom traduit selon la langue de Windows).
    Les membres de ce groupe peuvent ouvrir une session ETW, ce dont
    PerfOverlay a besoin pour lire les Present() du jeu.

    Le script se relance tout seul en administrateur (fenêtre UAC) et garde le
    compte d'origine comme cible. À faire une seule fois ; il faut ensuite
    fermer puis rouvrir la session Windows.

.EXAMPLE
    Clic droit sur ce fichier > « Exécuter avec PowerShell »
#>
param([string]$User = "$env:USERDOMAIN\$env:USERNAME")

$ErrorActionPreference = "Stop"
$sid = "S-1-5-32-559"

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = (New-Object Security.Principal.WindowsPrincipal($id)).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)

if (-not $isAdmin) {
    Write-Host "Demande des droits administrateur (UAC)..."
    $argList = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -User `"$User`""
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList
    exit
}

$group = (New-Object Security.Principal.SecurityIdentifier($sid)).Translate(
    [Security.Principal.NTAccount]).Value
Write-Host "Groupe : $group"
Write-Host "Compte : $User"

try {
    Add-LocalGroupMember -SID $sid -Member $User -ErrorAction Stop
    Write-Host "OK : compte ajouté." -ForegroundColor Green
}
catch {
    if ($_.FullyQualifiedErrorId -like "*MemberExists*") {
        Write-Host "Le compte est déjà membre du groupe." -ForegroundColor Yellow
    } else {
        Write-Host "Échec : $($_.Exception.Message)" -ForegroundColor Red
        Read-Host "Entrée pour fermer"
        exit 1
    }
}

Write-Host ""
Write-Host "Fermez puis rouvrez votre session Windows pour activer le droit."
Write-Host "Vérification (console normale) :  whoami /groups | findstr S-1-5-32-559"
Read-Host "Entrée pour fermer"
