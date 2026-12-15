# VADIUM Remote: test inštalácie a odinštalovania na čistom Windows (GitHub Actions).
# 1. nasimuluje pokazenú staršiu inštaláciu (rustdesk.exe namiesto VADIUM-Remote.exe),
# 2. nainštaluje VADIUM-Remote-Host.exe cez ňu a overí výsledok,
# 3. odinštaluje ho príkazom zo zoznamu aplikácií a overí, že nič nezostalo.
# uni.vadium.sk je počas testu presmerované na 127.0.0.1, aby sa testovací počítač nenahlásil do UNI.
param([Parameter(Mandatory)][string]$Installer)

$ErrorActionPreference = 'Stop'
$app = 'VADIUM-Remote'
$dir = Join-Path $env:ProgramFiles $app
$exe = Join-Path $dir "$app.exe"
$key = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$app"
$thumb = 'CF44E7BDF87D811B5C4B90AF0A02F1F4B90F9072'
$startMenu = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\$app"
$script:failed = 0

function Check([string]$name, [scriptblock]$test) {
    $ok = $false
    try { $ok = [bool](& $test) } catch { $ok = $false }
    Write-Host ("  [{0}] {1}" -f ($(if ($ok) { 'OK' } else { 'CHYBA' }), $name))
    if (-not $ok) { $script:failed++ }
}
function WaitFor([string]$what, [int]$seconds, [scriptblock]$test) {
    $until = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $until) {
        try { if (& $test) { return } } catch {}
        Start-Sleep -Seconds 3
    }
    Write-Host "  (čakanie na '$what' vypršalo po $seconds s)"
}
function RunWait([string]$file, [string]$args1, [int]$seconds) {
    # Start-Process -Wait by čakal aj na procesy spustené inštalátorom (bežiaci VADIUM Remote) a test by zamrzol.
    $p = Start-Process -FilePath $file -ArgumentList $args1 -PassThru
    if (-not $p.WaitForExit($seconds * 1000)) { Write-Host "  ($file $args1 nedobehol do $seconds s, pokračujem kontrolami)" }
    else { Write-Host "  ($file $args1 skončil s kódom $($p.ExitCode))" }
}
function HasCert([string]$store) { [bool](Get-ChildItem "Cert:\LocalMachine\$store" | Where-Object Thumbprint -eq $thumb) }
function PathOf([string]$value) { ($value -replace '^"([^"]+)".*$', '$1') -replace ',\d+$', '' }

Write-Host '== Príprava: blokujem uni.vadium.sk a simulujem pokazenú staršiu inštaláciu'
Add-Content -Path "$env:WINDIR\System32\drivers\etc\hosts" -Value "`n127.0.0.1 uni.vadium.sk"
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item $Installer (Join-Path $dir 'rustdesk.exe')
New-Item -Force $key | Out-Null
Set-ItemProperty $key DisplayName $app
Set-ItemProperty $key UninstallString "`"$exe`" --uninstall"
Set-ItemProperty $key DisplayIcon $exe

Write-Host '== Inštalácia'
$hostExe = Join-Path (Split-Path $Installer) 'VADIUM-Remote-Host.exe'
Copy-Item $Installer $hostExe -Force
RunWait $hostExe '--silent-install' 300
WaitFor 'služba beží' 300 { (Get-Service $app -ErrorAction Stop).Status -eq 'Running' -and (Test-Path $exe) }
Start-Sleep -Seconds 10

Check 'program VADIUM-Remote.exe existuje' { Test-Path $exe }
Check 'rustdesk.exe v priečinku nezostal' { -not (Test-Path (Join-Path $dir 'rustdesk.exe')) }
Check 'služba VADIUM-Remote beží' { (Get-Service $app).Status -eq 'Running' }
Check 'služba spúšťa VADIUM-Remote.exe' { (Get-CimInstance Win32_Service -Filter "Name='$app'").PathName -like "*$app.exe*" }
Check 'certifikát VÁDIUM-IT v Root' { HasCert 'Root' }
Check 'certifikát VÁDIUM-IT v TrustedPublisher' { HasCert 'TrustedPublisher' }
Check 'záznam v zozname aplikácií' { Test-Path $key }
Check 'ikonka v zozname aplikácií ukazuje na existujúci súbor' { Test-Path (PathOf (Get-ItemProperty $key).DisplayIcon) }
Check 'príkaz na odinštalovanie ukazuje na existujúci súbor' { Test-Path (PathOf (Get-ItemProperty $key).UninstallString) }
Check 'odkaz v ponuke Štart' { Test-Path $startMenu }

Write-Host '== Odinštalovanie (príkaz zo zoznamu aplikácií)'
$uninstall = (Get-ItemProperty $key).UninstallString
$uexe = PathOf $uninstall
RunWait $uexe '--uninstall' 300
WaitFor 'všetko odstránené' 180 { -not (Get-Service $app -ErrorAction SilentlyContinue) -and -not (Test-Path $dir) -and -not (Test-Path $key) }

Check 'služba odstránená' { -not (Get-Service $app -ErrorAction SilentlyContinue) }
Check 'priečinok programu odstránený' { -not (Test-Path $dir) }
Check 'záznam v zozname aplikácií odstránený' { -not (Test-Path $key) }
Check 'odkaz v ponuke Štart odstránený' { -not (Test-Path $startMenu) }
Check 'certifikát odstránený z Root' { -not (HasCert 'Root') }
Check 'certifikát odstránený z TrustedPublisher' { -not (HasCert 'TrustedPublisher') }
Check 'žiadny proces VADIUM-Remote nebeží' { -not (Get-Process -Name $app -ErrorAction SilentlyContinue) }

if ($script:failed) { Write-Host "Test zlyhal: $($script:failed) kontrol." ; exit 1 }
Write-Host 'Test inštalácie a odinštalovania prešiel.'
