<#
.SYNOPSIS
  Installs the Artemis Sensor on Windows Server as the service ArtemisSensor.

.DESCRIPTION
  Sends host metrics, IIS metrics and request logs, and the Event Log to the
  Artemis hub; runs the OpenTelemetry intake on 127.0.0.1:4317/4318; follows
  Manage Observability (pause, remove, update itself, renew its certificate).

  .\install.ps1 -Token aet_... -Group web-iis -Project shop -Env production
  .\install.ps1 ... -LogFiles 'D:\ApplicationLog\telephony-service\telephony-*.json'
  .\install.ps1 ... -Apm all
  .\install.ps1 -Uninstall

  The token comes from Manage Observability > Hosts > Add hosts. One token
  enrolls every host of the group until it expires; each host makes its own
  key, which never leaves it.

  The service runs as LocalSystem: it reads IIS's configuration and log
  directories and the performance counters, which other accounts cannot by
  default. C:\ProgramData\Artemis (key, state, binary) is readable by
  SYSTEM and Administrators only.
#>
[CmdletBinding()]
param(
  [string]$Token,
  [string]$Group,
  [string]$Project,
  [string]$Env,
  [string]$Domain = "platform.example.com",
  # Default: artemis-sensor.exe next to this script (resolved below: $PSScriptRoot
  # is empty in a parameter default when run through WinRM or a pipeline).
  [string]$Binary,
  # Application log files to send, e.g.
  #   'D:\ApplicationLog\telephony-service\telephony-*.json'
  #   'telephony-api=D:\Logs\api-*.json;telephony-worker=D:\Logs\worker-*.json'
  # `;` between patterns (spaces too when no path has one), `*` in the file
  # name, `name=` before a pattern to name its service; without it the
  # service is the file name less its date. Omitted: keeps the installed value.
  [string]$LogFiles,
  # Traces with OpenTelemetry .NET once the agent runs: "all" for every
  # application pool that serves an application, or pool names separated by
  # ",". Each pool is recycled once (never iisreset). Omitted: no change.
  [string]$Apm,
  [string]$EventChannels = "Application,System",
  [ValidateSet(1, 2, 3, 4)][int]$EventLevel = 3,
  [string]$Services = "W3SVC,WAS,ArtemisSensor,MSSQLSERVER,W32Time,WinRM",
  [switch]$Uninstall
)
$ErrorActionPreference = "Stop"
$name = "ArtemisSensor"
$root = Join-Path $env:ProgramData "Artemis"
$bin = Join-Path $root "bin\artemis-sensor.exe"

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
  [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw "Run from an elevated PowerShell (Run as administrator)." }

function Stop-Agent {
  $svc = Get-Service -Name $name -ErrorAction SilentlyContinue
  if ($svc -and $svc.Status -ne "Stopped") {
    Stop-Service -Name $name -Force
    $svc.WaitForStatus("Stopped", [TimeSpan]::FromSeconds(30))
  }
}

if ($Uninstall) {
  Stop-Agent
  if (Get-Service -Name $name -ErrorAction SilentlyContinue) { & sc.exe delete $name | Out-Null }
  Remove-Item -Recurse -Force (Join-Path $root "bin") -ErrorAction SilentlyContinue
  Write-Host "removed; $root\certs and $root\state are kept"
  exit 0
}

if (-not $Group -or -not $Project -or -not $Env) { throw "-Group, -Project and -Env are required." }
if ($Group -notmatch '^[a-z0-9]([a-z0-9-]*[a-z0-9])?$') { throw "-Group: lower-case letters, digits and dashes only." }
$certs = Join-Path $root "certs"
if (-not $Token -and -not (Test-Path (Join-Path $certs "collector.key"))) {
  throw "-Token is required (Manage Observability > Hosts > Add hosts)."
}
if (-not $Binary) {
  $here = if ($PSScriptRoot) { $PSScriptRoot }
          elseif ($MyInvocation.MyCommand.Path) { Split-Path -Parent $MyInvocation.MyCommand.Path }
          else { (Get-Location).Path }
  $Binary = Join-Path $here "artemis-sensor.exe"
}
if (-not (Test-Path $Binary)) { throw "No agent binary at $Binary; pass -Binary <path to artemis-sensor.exe>." }
# A reinstall without -LogFiles keeps the files the service already reads.
if (-not $PSBoundParameters.ContainsKey("LogFiles")) {
  $old = (Get-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Services\$name" -Name Environment -ErrorAction SilentlyContinue).Environment
  $LogFiles = ($old | Where-Object { $_ -like "ARTEMIS_LOG_FILES=*" } | Select-Object -First 1) -replace "^ARTEMIS_LOG_FILES=", ""
}

foreach ($d in @($root, (Join-Path $root "bin"), $certs, (Join-Path $root "state"))) {
  New-Item -ItemType Directory -Force -Path $d | Out-Null
}
# SYSTEM and Administrators only: the directory holds the host's private key.
$acl = New-Object Security.AccessControl.DirectorySecurity
$acl.SetAccessRuleProtection($true, $false)
foreach ($who in @("NT AUTHORITY\SYSTEM", "BUILTIN\Administrators")) {
  $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule(
    $who, "FullControl", "ContainerInherit,ObjectInherit", "None", "Allow")))
}
Set-Acl -Path $root -AclObject $acl

Stop-Agent
Copy-Item -Force $Binary "$bin.new"
Move-Item -Force "$bin.new" $bin
# A new install of a host removed in Artemis Insight runs again.
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $root "state\removed"), (Join-Path $root "state\update.json")

$environment = @(
  "ARTEMIS_PLATFORM=windows",
  "ARTEMIS_CLUSTER=$Group",
  "ARTEMIS_PROJECT=$Project",
  "ARTEMIS_ENV=$Env",
  "ARTEMIS_ENDPOINT=https://$Domain/agent/otlp",
  "ARTEMIS_LOGS_ENDPOINT=https://$Domain/agent/logs/otlp",
  "ARTEMIS_ENROLL_URL=https://$Domain",
  "ARTEMIS_METRICS_WRITE=remote",
  "ARTEMIS_CERTS=$certs",
  "ARTEMIS_STATE_DIR=$(Join-Path $root 'state')",
  "ARTEMIS_EVENT_CHANNELS=$EventChannels",
  "ARTEMIS_EVENT_LEVEL=$EventLevel",
  "ARTEMIS_WINDOWS_SERVICES=$Services"
)
if ($LogFiles) { $environment += "ARTEMIS_LOG_FILES=$LogFiles" }

if ($Token) {
  foreach ($e in $environment) { $k, $v = $e -split "=", 2; Set-Item -Path "Env:$k" -Value $v }
  $env:ARTEMIS_ENROLL_TOKEN = $Token
  & $bin enroll
  if ($LASTEXITCODE -ne 0) { throw "Enrollment failed (see above)." }
  Remove-Item Env:ARTEMIS_ENROLL_TOKEN
}

if (-not (Get-Service -Name $name -ErrorAction SilentlyContinue)) {
  New-Service -Name $name -DisplayName "Artemis Sensor" -StartupType Automatic `
    -BinaryPathName "`"$bin`" service" `
    -Description "Artemis observability agent: host, IIS and Event Log telemetry." | Out-Null
}
# The service manager hands these to the service as its environment.
Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Services\$name" -Name Environment -Type MultiString -Value $environment
# Restart after a crash or a self-update (exit 75); a removal stops cleanly.
& sc.exe failure $name reset= 86400 actions= restart/5000/restart/5000/restart/30000 | Out-Null
& sc.exe failureflag $name 1 | Out-Null

Start-Service -Name $name
Start-Sleep -Seconds 5
$svc = Get-Service -Name $name
if ($svc.Status -ne "Running") { throw "The service did not stay running; see Event Viewer > Windows Logs > Application." }
$version = (& $bin version)
Write-Host "$version running as $Group on $env:COMPUTERNAME"

if ($Apm) {
  # A pool that cannot be traced is reported; the agent stays installed.
  $targets = if ($Apm.Trim() -eq "all") { "" } else { $Apm -split "," | ForEach-Object { $_.Trim() } | Where-Object { $_ } }
  foreach ($pool in $targets) {
    if ($pool) { & $bin host-apm enable --pool $pool --recycle } else { & $bin host-apm enable --all --recycle }
    if ($LASTEXITCODE -ne 0) { Write-Warning "APM: $(if ($pool) { $pool } else { 'the application pools' }) not traced (see above)" }
  }
}
