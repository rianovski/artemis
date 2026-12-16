//! APM for IIS application pools (phase 18.10): OpenTelemetry .NET zero-code
//! instrumentation (.NET Framework 4.6.2+ and .NET 6+), mirrored in the
//! registry, turned on one pool at a time. Run as administrator:
//!
//! ```text
//! artemis-sensor host-apm enable  --pool TelephonyApi [--service telephony-api] [--recycle]
//! artemis-sensor host-apm enable  --all [--recycle]
//! artemis-sensor host-apm disable --pool TelephonyApi [--recycle]
//! artemis-sensor host-apm status
//! ```
//!
//! The variables go on the pool itself (applicationHost.config, IIS 10), so
//! only that pool is instrumented and only that pool is recycled — never an
//! `iisreset`. Without `--recycle` the pool picks them up at its next
//! recycle. .NET Framework apps also need the instrumentation's assemblies in
//! the GAC; they are registered as the official installer does.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::Command;

const ENDPOINT: &str = "http://127.0.0.1:4318";
const PROFILER: &str = "{918728DD-259F-4A6A-AC2B-B85E1B658318}";
const AGENT_SERVICE: &str = "ArtemisSensor";
/// Every variable this command sets; `disable` removes exactly these.
const OURS: [&str; 19] = [
    "COR_ENABLE_PROFILING",
    "COR_PROFILER",
    "COR_PROFILER_PATH_32",
    "COR_PROFILER_PATH_64",
    "CORECLR_ENABLE_PROFILING",
    "CORECLR_PROFILER",
    "CORECLR_PROFILER_PATH_32",
    "CORECLR_PROFILER_PATH_64",
    "ASPNETCORE_HOSTINGSTARTUPASSEMBLIES",
    "DOTNET_STARTUP_HOOKS",
    "OTEL_DOTNET_AUTO_HOME",
    "OTEL_SERVICE_NAME",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_TRACES_EXPORTER",
    "OTEL_METRICS_EXPORTER",
    "OTEL_LOGS_EXPORTER",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_TRACES_SAMPLER",
];

pub fn main(args: &[String]) -> Result<(), String> {
    let mut pool: Option<String> = None;
    let mut service: Option<String> = None;
    let mut recycle = false;
    let mut all = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--recycle" | "--restart" => recycle = true,
            "--all" => all = true,
            flag @ ("--pool" | "--service") => {
                let v = args
                    .get(i + 1)
                    .ok_or(format!("{flag} needs a value"))?
                    .clone();
                if flag == "--pool" {
                    pool = Some(v);
                } else {
                    service = Some(v);
                }
                i += 1;
            }
            "--unit" | "--lang" => {
                return Err("on Windows, name an IIS application pool: --pool NAME".into())
            }
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    match args.first().map(String::as_str) {
        Some("enable") if all => {
            if pool.is_some() || service.is_some() {
                return Err("--all names no pool or service: each pool's service is its name".into());
            }
            enable_all(recycle)
        }
        Some("enable") => {
            let pool = pool_name(pool.as_deref().ok_or("--pool is required")?)?;
            let service = service.unwrap_or_else(|| default_service(&pool));
            enable(&pool, &service, recycle)
        }
        Some("disable") => {
            let pool = pool_name(pool.as_deref().ok_or("--pool is required")?)?;
            disable(&pool, recycle)
        }
        Some("status") => status(),
        _ => Err("usage: artemis-sensor host-apm enable (--pool NAME [--service S] | --all) [--recycle] | disable --pool NAME [--recycle] | status".into()),
    }
}

/// An application pool name that fits in an appcmd selector.
pub(crate) fn pool_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['\'', '"', '[', ']']) {
        return Err(format!(
            "{name:?} is not an application pool name appcmd can address"
        ));
    }
    Ok(name.to_string())
}

/// `TelephonyApi` → `telephonyapi`, `Default Web Site` → `default-web-site`.
pub(crate) fn default_service(pool: &str) -> String {
    let mut s = String::new();
    for c in pool.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    s.trim_matches('-').to_string()
}

/// Under Program Files: IIS pool identities can read it (the official
/// installer's default for the same reason); C:\ProgramData\Artemis is locked
/// to SYSTEM and Administrators.
fn install_dir() -> PathBuf {
    let base = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    Path::new(&base).join("Artemis").join("apm").join("dotnet")
}

fn appcmd() -> PathBuf {
    let root = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    Path::new(&root).join(r"system32\inetsrv\appcmd.exe")
}

fn run(program: &Path, args: &[String]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{} {}: {}",
            program.display(),
            args.first().map(String::as_str).unwrap_or(""),
            if err.trim().is_empty() {
                text.trim()
            } else {
                err.trim()
            }
        ));
    }
    Ok(text)
}

/// The variables a pool gets: the official installer's table for this
/// directory, then where to send traces and what to call them.
fn pool_env(dir: &str, service: &str, attributes: &str) -> Vec<(&'static str, String)> {
    let native = |arch: &str| format!(r"{dir}\{arch}\OpenTelemetry.AutoInstrumentation.Native.dll");
    vec![
        ("COR_ENABLE_PROFILING", "1".into()),
        ("COR_PROFILER", PROFILER.into()),
        ("COR_PROFILER_PATH_32", native("win-x86")),
        ("COR_PROFILER_PATH_64", native("win-x64")),
        ("CORECLR_ENABLE_PROFILING", "1".into()),
        ("CORECLR_PROFILER", PROFILER.into()),
        ("CORECLR_PROFILER_PATH_32", native("win-x86")),
        ("CORECLR_PROFILER_PATH_64", native("win-x64")),
        (
            "ASPNETCORE_HOSTINGSTARTUPASSEMBLIES",
            "OpenTelemetry.AutoInstrumentation.AspNetCoreBootstrapper".into(),
        ),
        (
            "DOTNET_STARTUP_HOOKS",
            format!(r"{dir}\net\OpenTelemetry.AutoInstrumentation.StartupHook.dll"),
        ),
        ("OTEL_DOTNET_AUTO_HOME", dir.to_string()),
        ("OTEL_SERVICE_NAME", service.to_string()),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", ENDPOINT.into()),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".into()),
        ("OTEL_TRACES_EXPORTER", "otlp".into()),
        ("OTEL_METRICS_EXPORTER", "none".into()),
        ("OTEL_LOGS_EXPORTER", "none".into()),
        ("OTEL_RESOURCE_ATTRIBUTES", attributes.to_string()),
        // Browsers and gateways in front of IIS apps often send a
        // traceparent marked not sampled (a fixed id per page session); the
        // default parent-based sampler then drops every request span and
        // only background work (Hangfire's SQL) reaches APM.
        ("OTEL_TRACES_SAMPLER", "always_on".into()),
    ]
}

const SECTION: &str = "-section:system.applicationHost/applicationPools";

/// appcmd's argument that adds one variable to a pool.
fn add_arg(pool: &str, name: &str, value: &str) -> String {
    format!("/+[name='{pool}'].environmentVariables.[name='{name}',value='{value}']")
}

fn remove_arg(pool: &str, name: &str) -> String {
    format!("/-[name='{pool}'].environmentVariables.[name='{name}']")
}

/// `host.name` plus, from the agent service's settings, the group and the
/// environment, so traces name the server as the Hosts tab does.
fn resource_attributes() -> String {
    let mut attrs = vec![format!("host.name={}", crate::enroll::host_name())];
    let key = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{AGENT_SERVICE}");
    let reg = Path::new(&std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into()))
        .join(r"system32\reg.exe");
    if let Ok(text) = run(
        &reg,
        &["query".into(), key, "/v".into(), "Environment".into()],
    ) {
        attrs.extend(attributes_from_reg(&text));
    }
    attrs.join(",")
}

/// `reg query … /v Environment` prints a REG_MULTI_SZ joined by `\0`.
fn attributes_from_reg(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(line) = text.lines().find(|l| l.contains("REG_MULTI_SZ")) else {
        return out;
    };
    let values = line.split("REG_MULTI_SZ").nth(1).unwrap_or("").trim();
    for item in values.split("\\0") {
        if let Some(v) = item.strip_prefix("ARTEMIS_ENV=") {
            out.push(format!("deployment.environment={}", v.trim()));
        } else if let Some(v) = item.strip_prefix("ARTEMIS_CLUSTER=") {
            out.push(format!("service.namespace={}", v.trim()));
        }
    }
    out
}

/// Registers the .NET Framework assemblies in the GAC, as the official
/// module's Register-AssembliesInGAC does (pinned to net472 on 4.7.2+).
fn gac_script(dir: &str) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
$installDir = '{dir}'
[System.Reflection.Assembly]::Load('System.EnterpriseServices, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b03f5f7f11d50a3a') | Out-Null
$publish = New-Object System.EnterpriseServices.Internal.Publish
$release = Get-ItemPropertyValue -LiteralPath 'HKLM:SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full' -Name Release
$fx = $null
if ($release -ge 461808) {{ $fx = 'net472' }} elseif ($release -ge 461308) {{ $fx = 'net471' }} elseif ($release -ge 460798) {{ $fx = 'net47' }} elseif ($release -ge 394802) {{ $fx = 'net462' }}
if (-not $fx) {{ Write-Output 'skip: .NET Framework below 4.6.2'; exit 0 }}
$dlls = @(Get-ChildItem -Path "$installDir\netfx\" -Filter *.dll -File) + @(Get-ChildItem -Path "$installDir\netfx\$fx\" -Filter *.dll -File)
foreach ($link in @(Get-ChildItem -Path "$installDir\netfx\$fx\" -Filter *.dll.link -File)) {{
  $target = (Get-Content $link.FullName).Trim()
  $dlls += @(Get-ChildItem -Path "$installDir\netfx\$target\$($link.BaseName)" -File)
}}
$n = 0
foreach ($d in $dlls) {{
  if ($d.Name -in @('grpc_csharp_ext.x64.dll', 'grpc_csharp_ext.x86.dll')) {{ continue }}
  $publish.GacInstall($d.FullName); $n++
}}
Write-Output "registered $n assemblies ($fx)"
"#
    )
}

fn powershell(script: &str) -> Result<String, String> {
    let root = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let ps = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    run(
        &ps,
        &[
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-Command".into(),
            script.into(),
        ],
    )
}

/// Pulls the tracer when the installed one is another version, then puts
/// its .NET Framework assemblies in the GAC. Returns the directory.
fn ensure_tracer() -> Result<PathBuf, String> {
    let image = crate::hostapm::image("dotnet-windows").ok_or("no .NET tracer image")?;
    let dir = install_dir();
    let marker = dir.join(".image");
    if std::fs::read_to_string(&marker).ok().as_deref() == Some(image.as_str()) {
        return Ok(dir);
    }
    println!("downloading the .NET tracer ({image})");
    let parent = dir.parent().ok_or("bad install directory")?;
    let tmp = parent.join(".dotnet.new");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    crate::hostapm::pull(&image, &tmp, "dotnet-windows")?;
    if !tmp
        .join(r"win-x64\OpenTelemetry.AutoInstrumentation.Native.dll")
        .exists()
    {
        return Err("the tracer image has no win-x64 profiler".into());
    }
    // A pool that still has the old profiler loaded holds its files open.
    if dir.exists() {
        let old = parent.join(".dotnet.old");
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(&dir, &old).map_err(|e| {
            format!(
                "{}: {e} (recycle the pools that use it, then try again)",
                dir.display()
            )
        })?;
        let _ = std::fs::remove_dir_all(&old);
    }
    std::fs::rename(&tmp, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let gac = powershell(&gac_script(&dir.to_string_lossy()))?;
    println!(".NET Framework: {}", gac.trim());
    std::fs::write(&marker, &image).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn pool_exists(pool: &str) -> Result<(), String> {
    run(
        &appcmd(),
        &["list".into(), "apppool".into(), format!("/name:{pool}")],
    )
    .ok()
    .filter(|t| !t.trim().is_empty())
    .map(|_| ())
    .ok_or_else(|| {
        format!("IIS has no application pool named {pool:?} (appcmd list apppool shows them)")
    })
}

fn recycle_pool(pool: &str) -> Result<(), String> {
    run(
        &appcmd(),
        &[
            "recycle".into(),
            "apppool".into(),
            format!("/apppool.name:{pool}"),
        ],
    )
    .map(|_| ())
}

/// Takes our variables off a pool; one it never had is not an error.
fn clear(pool: &str) {
    for name in OURS {
        let _ = run(
            &appcmd(),
            &[
                "set".into(),
                "config".into(),
                SECTION.into(),
                remove_arg(pool, name),
                "/commit:apphost".into(),
            ],
        );
    }
}

pub(crate) fn enable(pool: &str, service: &str, recycle: bool) -> Result<(), String> {
    if !appcmd().exists() {
        return Err("IIS is not installed here (no appcmd.exe)".into());
    }
    pool_exists(pool)?;
    let dir = ensure_tracer()?;
    clear(pool);
    for (name, value) in pool_env(&dir.to_string_lossy(), service, &resource_attributes()) {
        if value.contains('\'') {
            return Err(format!(
                "{name} would hold a quote appcmd cannot store: {value}"
            ));
        }
        run(
            &appcmd(),
            &[
                "set".into(),
                "config".into(),
                SECTION.into(),
                add_arg(pool, name, &value),
                "/commit:apphost".into(),
            ],
        )?;
    }
    if recycle {
        recycle_pool(pool)?;
        println!("{pool}: APM on (service {service}); pool recycled");
    } else {
        println!("{pool}: APM on at its next recycle (service {service}); recycle it when it suits: artemis-sensor host-apm enable --pool \"{pool}\" --recycle");
    }
    Ok(())
}

/// What this server could trace, for Artemis Insight: the pools serving an
/// application and the pools with APM on. (pool, service, on)
pub(crate) fn targets() -> Vec<(String, String, bool)> {
    if !appcmd().exists() {
        return Vec::new();
    }
    let on = run(
        &appcmd(),
        &[
            "list".into(),
            "config".into(),
            SECTION.into(),
            "/xml".into(),
        ],
    )
    // A pool set up by an older agent counts as off, so Artemis Insight'
    // choice turns it on again with every variable this agent sets.
    .map(|xml| current_pools_with_apm(&xml))
    .unwrap_or_default();
    let apps = run(&appcmd(), &["list".into(), "app".into()])
        .map(|t| pools_with_apps(&t))
        .unwrap_or_default();
    merge_targets(&apps, &on)
}

fn merge_targets(apps: &[String], on: &[(String, String)]) -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = on
        .iter()
        .map(|(p, s)| (p.clone(), s.clone(), true))
        .collect();
    for pool in apps {
        if !out.iter().any(|(p, _, _)| p == pool) {
            out.push((pool.clone(), default_service(pool), false));
        }
    }
    out.sort();
    out
}

/// Every pool that serves at least one application, each under its own
/// service name; one that fails is reported and the others still go on.
fn enable_all(recycle: bool) -> Result<(), String> {
    if !appcmd().exists() {
        return Err("IIS is not installed here (no appcmd.exe)".into());
    }
    let pools = pools_with_apps(&run(&appcmd(), &["list".into(), "app".into()])?);
    if pools.is_empty() {
        println!("no application pool serves an application: nothing to trace");
        return Ok(());
    }
    let mut failed = Vec::new();
    for pool in &pools {
        let result = pool_name(pool).and_then(|p| enable(&p, &default_service(&p), recycle));
        if let Err(e) = result {
            eprintln!("{pool}: {e}");
            failed.push(pool.as_str());
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("APM is not on for {}", failed.join(", ")))
    }
}

/// The pools named in `appcmd list app`, each once, in order:
/// `APP "Default Web Site/" (applicationPool:DefaultAppPool)`.
fn pools_with_apps(text: &str) -> Vec<String> {
    let mut pools: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.split("(applicationPool:").nth(1) {
            let pool = rest.rsplit_once(')').map_or(rest, |(p, _)| p).trim();
            if !pool.is_empty() && !pools.iter().any(|p| p == pool) {
                pools.push(pool.to_string());
            }
        }
    }
    pools
}

pub(crate) fn disable(pool: &str, recycle: bool) -> Result<(), String> {
    if !appcmd().exists() {
        return Err("IIS is not installed here (no appcmd.exe)".into());
    }
    pool_exists(pool)?;
    clear(pool);
    if recycle {
        recycle_pool(pool)?;
    }
    println!(
        "{pool}: APM off{}",
        if recycle {
            "; pool recycled"
        } else {
            " at its next recycle"
        }
    );
    Ok(())
}

fn status() -> Result<(), String> {
    let xml = run(
        &appcmd(),
        &[
            "list".into(),
            "config".into(),
            SECTION.into(),
            "/xml".into(),
        ],
    )?;
    let on = pools_with_apm(&xml);
    if on.is_empty() {
        println!("no application pool has APM on");
    }
    for (pool, service) in on {
        println!("{pool}\t{service}");
    }
    Ok(())
}

/// Pools whose environment names our profiler, with their service name, from
/// `appcmd list config -section:…applicationPools /xml`.
fn pools_with_apm(xml: &str) -> Vec<(String, String)> {
    scan_pools(xml)
        .into_iter()
        .map(|(pool, service, _)| (pool, service))
        .collect()
}

/// Pools with APM on whose variables are all current (an older agent left
/// out a variable this one sets, such as OTEL_TRACES_SAMPLER).
fn current_pools_with_apm(xml: &str) -> Vec<(String, String)> {
    scan_pools(xml)
        .into_iter()
        .filter(|(.., current)| *current)
        .map(|(pool, service, _)| (pool, service))
        .collect()
}

/// (pool, service, every variable of ours present) for each pool with APM on.
fn scan_pools(xml: &str) -> Vec<(String, String, bool)> {
    // A pool's variables are `<add name=…/>` too, inside its <environmentVariables>.
    let mut out = Vec::new();
    let (mut pool, mut service, mut ours, mut in_env) =
        (String::new(), String::new(), false, false);
    let mut seen: Vec<String> = Vec::new();
    for seg in xml.split("<add name=\"").skip(1) {
        let Some((name, rest)) = seg.split_once('"') else {
            continue;
        };
        if !in_env {
            (pool, service, ours) = (name.to_string(), "?".to_string(), false);
            seen.clear();
        } else {
            seen.push(name.to_string());
            if name == "COR_PROFILER" && rest.contains(PROFILER) {
                ours = true;
            } else if name == "OTEL_SERVICE_NAME" {
                if let Some(v) = rest
                    .split("value=\"")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                {
                    service = v.to_string();
                }
            }
        }
        if seg.contains("<environmentVariables>") {
            in_env = true;
        }
        if seg.contains("</environmentVariables>") {
            in_env = false;
            if ours {
                let current = OURS.iter().all(|n| seen.iter().any(|s| s == n));
                out.push((pool.clone(), service.clone(), current));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_names() {
        assert_eq!(pool_name(" TelephonyApi ").unwrap(), "TelephonyApi");
        assert!(pool_name("a'b").is_err());
        assert!(pool_name("").is_err());
        assert_eq!(default_service("Default Web Site"), "default-web-site");
        assert_eq!(default_service("TelephonyApi"), "telephonyapi");
    }

    #[test]
    fn env_matches_the_official_table() {
        let env = pool_env(r"C:\Program Files\Artemis\apm\dotnet", "api", "host.name=x");
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(
            get("COR_PROFILER_PATH_64"),
            r"C:\Program Files\Artemis\apm\dotnet\win-x64\OpenTelemetry.AutoInstrumentation.Native.dll"
        );
        assert_eq!(
            get("DOTNET_STARTUP_HOOKS"),
            r"C:\Program Files\Artemis\apm\dotnet\net\OpenTelemetry.AutoInstrumentation.StartupHook.dll"
        );
        assert_eq!(get("CORECLR_PROFILER"), PROFILER);
        assert_eq!(env.len(), OURS.len());
        assert!(env.iter().all(|(n, _)| OURS.contains(n)));
    }

    #[test]
    fn targets_merge_apps_and_traced_pools() {
        let apps = vec!["DefaultAppPool".to_string(), "Telephony".to_string()];
        let on = vec![("Telephony".to_string(), "telephony-api".to_string())];
        assert_eq!(
            merge_targets(&apps, &on),
            vec![
                (
                    "DefaultAppPool".to_string(),
                    "defaultapppool".to_string(),
                    false
                ),
                ("Telephony".to_string(), "telephony-api".to_string(), true),
            ]
        );
    }

    #[test]
    fn apps_name_their_pools() {
        let text = "APP \"Default Web Site/\" (applicationPool:DefaultAppPool)\r\nAPP \"Telephony/api\" (applicationPool:Telephony Api)\r\nAPP \"Telephony/worker\" (applicationPool:Telephony Api)\r\n";
        assert_eq!(
            pools_with_apps(text),
            vec!["DefaultAppPool", "Telephony Api"]
        );
        assert!(pools_with_apps("").is_empty());
    }

    #[test]
    fn appcmd_selectors() {
        assert_eq!(
            add_arg("Api", "OTEL_SERVICE_NAME", "api"),
            "/+[name='Api'].environmentVariables.[name='OTEL_SERVICE_NAME',value='api']"
        );
        assert_eq!(
            remove_arg("Api", "X"),
            "/-[name='Api'].environmentVariables.[name='X']"
        );
    }

    #[test]
    fn reads_the_agent_settings() {
        let text = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\ArtemisSensor\r\n    Environment    REG_MULTI_SZ    ARTEMIS_HUB=https://x\\0ARTEMIS_CLUSTER=telephony-iis\\0ARTEMIS_ENV=prod\r\n";
        assert_eq!(
            attributes_from_reg(text),
            vec![
                "service.namespace=telephony-iis",
                "deployment.environment=prod"
            ]
        );
    }

    #[test]
    fn status_lists_instrumented_pools() {
        let xml = r#"<appcmd><CONFIG><system.applicationHost-applicationPools><applicationPools>
<add name="DefaultAppPool" />
<add name="TelephonyApi" managedRuntimeVersion="v4.0"><environmentVariables><add name="COR_PROFILER" value="{918728DD-259F-4A6A-AC2B-B85E1B658318}" /><add name="OTEL_SERVICE_NAME" value="telephony-api" /></environmentVariables></add>
</applicationPools></system.applicationHost-applicationPools></CONFIG></appcmd>"#;
        assert_eq!(
            pools_with_apm(xml),
            vec![("TelephonyApi".to_string(), "telephony-api".to_string())]
        );
        // Set up by an older agent: on, but not current, so it is set again.
        assert!(current_pools_with_apm(xml).is_empty());
        let vars: String = pool_env(r"C:\x", "telephony-api", "a=b")
            .iter()
            .map(|(n, v)| format!(r#"<add name="{n}" value="{v}" />"#))
            .collect();
        let full = format!(
            r#"<applicationPools><add name="TelephonyApi"><environmentVariables>{vars}</environmentVariables></add><add name="Other" /></applicationPools>"#
        );
        assert_eq!(
            current_pools_with_apm(&full),
            vec![("TelephonyApi".to_string(), "telephony-api".to_string())]
        );
    }
}

#[cfg(test)]
mod pull_tests {
    /// Pulls the mirrored tracer (network): `cargo test -p artemis-sensor mirrored_tracer -- --ignored`.
    #[test]
    #[ignore]
    fn mirrored_tracer() {
        let dir = std::env::temp_dir().join("artemis-dotnet-windows-pull");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let image = crate::hostapm::image("dotnet-windows").unwrap();
        crate::hostapm::pull(&image, &dir, "dotnet-windows").unwrap();
        for f in [
            "win-x64/OpenTelemetry.AutoInstrumentation.Native.dll",
            "win-x86/OpenTelemetry.AutoInstrumentation.Native.dll",
            "net/OpenTelemetry.AutoInstrumentation.StartupHook.dll",
        ] {
            assert!(dir.join(f).exists(), "{f}");
        }
        assert!(std::fs::read_dir(dir.join("netfx")).unwrap().count() > 10);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
