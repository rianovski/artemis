package httpapi

import (
	"archive/tar"
	"archive/zip"
	"compress/gzip"
	"context"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"path"
	"regexp"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// Host install in one line (phase 18): the bootstrap scripts are public and
// hold no secret; the package they fetch needs a live hosts token, the same
// one the agent then enrolls with.
//
//	curl -fsSL https://<host>/api/public/artemis/install.sh | sudo sh -s -- --token aet_… --cluster web --project shop --env production
//	& ([scriptblock]::Create((irm https://<host>/api/public/artemis/install.ps1))) -Token aet_… -Group web-iis -Project shop -Env production
const (
	HostInstallShPath  = "/api/public/artemis/install.sh"
	HostInstallPs1Path = "/api/public/artemis/install.ps1"
	HostPackagePath    = "/api/public/artemis/host-package"
)

// HostsTokens checks a hosts token without using it.
type HostsTokens interface {
	HostsTokenLive(ctx context.Context, token string) (bool, error)
}

// ArtemisHostInstallHandler serves the bootstrap scripts and the package.
type ArtemisHostInstallHandler struct {
	tokens   HostsTokens
	packages HostPackages
	window   artemisWindow
	links    *artemis.HostPackageLinks
}

func NewArtemisHostInstallHandler(tokens HostsTokens, packages HostPackages) *ArtemisHostInstallHandler {
	return &ArtemisHostInstallHandler{tokens: tokens, packages: packages, window: artemisWindow{limit: artemisEnrollPerMinute}}
}

// WithLinks also serves the package to enrolled hosts that update.
func (h *ArtemisHostInstallHandler) WithLinks(links *artemis.HostPackageLinks) *ArtemisHostInstallHandler {
	h.links = links
	return h
}

func (h *ArtemisHostInstallHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		writeMethodNotAllowed(w, "GET, HEAD")
		return
	}
	switch r.URL.Path {
	case HostInstallShPath:
		w.Header().Set("Content-Type", "text/x-shellscript; charset=utf-8")
		_, _ = io.WriteString(w, strings.ReplaceAll(hostInstallSh, "{{BASE}}", publicBase(r)))
	case HostInstallPs1Path:
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		// CRLF: Windows PowerShell 5.1 reads either, Notepad only this.
		body := strings.ReplaceAll(strings.ReplaceAll(hostInstallPs1, "{{BASE}}", publicBase(r)), "\n", "\r\n")
		_, _ = io.WriteString(w, body)
	case HostPackagePath:
		h.hostPackage(w, r)
	default:
		writeJSONError(w, http.StatusNotFound, "not found")
	}
}

// installHost is a name or address with an optional port. It is written into
// a script that root runs, so nothing else gets through.
var installHost = regexp.MustCompile(`^([A-Za-z0-9]([A-Za-z0-9.-]{0,252})|\[[0-9A-Fa-f:.]{2,45}\])(:[0-9]{1,5})?$`)

// publicBase is the scheme and host the script was fetched from, so the
// package comes from the same place (TLS is terminated at the gateway).
func publicBase(r *http.Request) string {
	host := r.Header.Get("X-Forwarded-Host")
	if host == "" {
		host = r.Host
	}
	host = strings.TrimSpace(strings.Split(host, ",")[0])
	if !installHost.MatchString(host) {
		host = "insight.example.com"
	}
	return "https://" + host
}

func (h *ArtemisHostInstallHandler) hostPackage(w http.ResponseWriter, r *http.Request) {
	// An update link proves itself; many hosts may update in one minute.
	if !h.links.Valid(r.URL.Query()) && !h.hostsToken(w, r) {
		return
	}
	osName := r.URL.Query().Get("os")
	if osName != "linux" && osName != "windows" {
		writeJSONError(w, http.StatusBadRequest, "os must be linux or windows")
		return
	}
	version := r.URL.Query().Get("version")
	if version == "" {
		latest, err := h.packages.Latest(r.Context())
		if err != nil {
			writeJSONError(w, http.StatusServiceUnavailable, "no host package is published yet")
			return
		}
		version = latest.Version
	}
	if !artemis.IsAgentRelease(version) {
		writeJSONError(w, http.StatusBadRequest, "version must be a release (vX.Y.Z)")
		return
	}
	pkg, err := h.packages.Package(r.Context(), version, osName)
	if err != nil {
		writeJSONError(w, http.StatusNotFound, "that package is not published")
		return
	}
	body, err := h.packages.OpenPackage(r.Context(), pkg)
	if err != nil {
		slog.Default().ErrorContext(r.Context(), "host package download failed", slog.String("cause", err.Error()))
		writeJSONError(w, http.StatusBadGateway, "the package could not be read from the registry")
		return
	}
	defer body.Close()
	name := fmt.Sprintf("artemis-sensor-%s-%s", osName, version)
	if r.URL.Query().Get("format") == "zip" {
		// Windows Server 2016 has Expand-Archive but no tar.exe.
		w.Header().Set("Content-Type", "application/zip")
		w.Header().Set("Content-Disposition", fmt.Sprintf("attachment; filename=%q", name+".zip"))
		w.WriteHeader(http.StatusOK)
		if r.Method == http.MethodHead {
			return
		}
		if err := tarGzToZip(body, w); err != nil {
			slog.Default().WarnContext(r.Context(), "host package zip failed", slog.String("cause", err.Error()))
		}
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("Content-Disposition", fmt.Sprintf("attachment; filename=%q", name+".tar.gz"))
	w.Header().Set("X-Content-SHA256", strings.TrimPrefix(pkg.Digest, "sha256:"))
	if pkg.Size > 0 {
		w.Header().Set("Content-Length", fmt.Sprint(pkg.Size))
	}
	w.WriteHeader(http.StatusOK)
	if r.Method == http.MethodHead {
		return
	}
	_, _ = io.Copy(w, body)
}

// hostsToken checks the hosts token of an install, and answers when it is not one.
func (h *ArtemisHostInstallHandler) hostsToken(w http.ResponseWriter, r *http.Request) bool {
	if !h.window.allow(time.Now()) {
		writeJSONError(w, http.StatusTooManyRequests, "too many requests")
		return false
	}
	token := strings.TrimSpace(strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer "))
	live, err := h.tokens.HostsTokenLive(r.Context(), token)
	if err != nil {
		slog.Default().ErrorContext(r.Context(), "host package token check failed", slog.String("cause", err.Error()))
		writeJSONError(w, http.StatusServiceUnavailable, "the package is unavailable")
		return false
	}
	if !live {
		writeJSONError(w, http.StatusForbidden, "the token is not a live hosts token (Manage Observability > Hosts > Add hosts)")
		return false
	}
	return true
}

// tarGzToZip rewrites a package's files (regular files only) as a zip.
func tarGzToZip(src io.Reader, dst io.Writer) error {
	gz, err := gzip.NewReader(src)
	if err != nil {
		return err
	}
	defer gz.Close()
	tr := tar.NewReader(gz)
	zw := zip.NewWriter(dst)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
		if hdr.Typeflag != tar.TypeReg {
			continue
		}
		name := path.Clean(strings.TrimPrefix(hdr.Name, "./"))
		if name == "." || strings.HasPrefix(name, "../") || path.IsAbs(name) {
			continue
		}
		modified := hdr.ModTime
		if modified.Year() < 1980 {
			// Reproducible packages carry 1970; a zip's DOS time starts in 1980.
			modified = time.Date(1980, 1, 1, 0, 0, 0, 0, time.UTC)
		}
		fh := &zip.FileHeader{Name: name, Method: zip.Deflate, Modified: modified}
		fh.SetMode(hdr.FileInfo().Mode())
		f, err := zw.CreateHeader(fh)
		if err != nil {
			return err
		}
		if _, err := io.Copy(f, tr); err != nil {
			return err
		}
	}
	return zw.Close()
}

const hostInstallSh = `#!/bin/sh
# Artemis Sensor for a Linux VM: downloads the package with the hosts token and
# runs its install.sh with the same arguments.
#   curl -fsSL {{BASE}}/api/public/artemis/install.sh | sudo sh -s -- --token aet_... --cluster GROUP --project PROJECT --env ENV
set -eu
token=""; prev=""
for a in "$@"; do
  [ "$prev" = "--token" ] && token=$a
  prev=$a
done
[ -n "$token" ] || { echo "--token is required (Manage Observability > Hosts > Add hosts)" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "run as root (sudo sh -s -- ...)" >&2; exit 2; }
case $(uname -m) in x86_64|amd64) ;; *) echo "only x86_64 hosts have a package" >&2; exit 2 ;; esac
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
echo "downloading the Artemis Sensor from {{BASE}}"
curl -fsSL -H "Authorization: Bearer $token" "{{BASE}}/api/public/artemis/host-package?os=linux" -o "$dir/agent.tar.gz"
tar -xzf "$dir/agent.tar.gz" -C "$dir"
sh "$dir/install.sh" "$@"
`

const hostInstallPs1 = `# Artemis Sensor for Windows Server: downloads the package with the hosts token
# and runs its install.ps1. From an elevated PowerShell:
#   & ([scriptblock]::Create((irm {{BASE}}/api/public/artemis/install.ps1))) -Token aet_... -Group GROUP -Project PROJECT -Env ENV
param(
  [Parameter(Mandatory = $true)][string]$Token,
  [Parameter(Mandatory = $true)][string]$Group,
  [Parameter(Mandatory = $true)][string]$Project,
  [Parameter(Mandatory = $true)][string]$Env,
  [string]$Version = "",
  # Passed on to the package's install.ps1: "all" or IIS pool names; log file patterns.
  [string]$Apm = "",
  [string]$LogFiles = ""
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$dir = Join-Path $env:TEMP ("artemis-sensor-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $dir | Out-Null
try {
  $zip = Join-Path $dir "agent.zip"
  Write-Host "downloading the Artemis Sensor from {{BASE}}"
  $uri = "{{BASE}}/api/public/artemis/host-package?os=windows&format=zip&version=$Version"
  Invoke-WebRequest -UseBasicParsing -Headers @{ Authorization = "Bearer $Token" } -OutFile $zip -Uri $uri
  Expand-Archive -Path $zip -DestinationPath $dir -Force
  Get-ChildItem -Recurse $dir | Unblock-File
  $installer = Join-Path $dir "install.ps1"
  $more = @()
  if ($Apm) { $more += @("-Apm", $Apm) }
  if ($LogFiles) { $more += @("-LogFiles", $LogFiles) }
  & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $installer -Token $Token -Group $Group -Project $Project -Env $Env @more
  if ($LASTEXITCODE -ne 0) { throw "install.ps1 failed (exit $LASTEXITCODE)" }
} finally {
  Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
}
`
