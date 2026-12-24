//! Text a Windows host hands the agent, read here so it is tested anywhere:
//! IIS's `applicationHost.config` (sites, their request log directories and
//! application pools) and Event Log records rendered as XML.

// Used by the Windows build; tested on every platform.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;

/// An IIS site as `applicationHost.config` declares it.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    pub name: String,
    pub id: String,
    /// Where its W3C files are (`<dir>\W3SVC<id>`), or the central directory.
    pub log_dir: PathBuf,
    pub pools: Vec<String>,
}

/// `%SystemDrive%\inetpub` → `C:\inetpub`, with `vars` giving the values.
pub fn expand_env(text: &str, vars: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match vars(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

const DEFAULT_LOG_DIR: &str = r"%SystemDrive%\inetpub\logs\LogFiles";

fn child<'a, 'i>(node: roxmltree::Node<'a, 'i>, tag: &str) -> Option<roxmltree::Node<'a, 'i>> {
    node.children().find(|n| n.has_tag_name(tag))
}

/// The sites, or the one central log when IIS writes all sites to one file.
pub fn iis_sites(config: &str, vars: &dyn Fn(&str) -> Option<String>) -> Result<Vec<Site>, String> {
    let doc = roxmltree::Document::parse(config).map_err(|e| e.to_string())?;
    let host = doc
        .descendants()
        .find(|n| n.has_tag_name("system.applicationHost"))
        .ok_or("no system.applicationHost section")?;
    let join = |dir: &str, leaf: &str| {
        let dir = expand_env(dir, vars);
        PathBuf::from(format!("{}\\{leaf}", dir.trim_end_matches(['\\', '/'])))
    };
    let mut sites = Vec::new();
    let log = child(host, "log");
    if log.and_then(|l| l.attribute("centralLogFileMode")) == Some("CentralW3C") {
        let dir = log
            .and_then(|l| child(l, "centralW3CLogFile"))
            .and_then(|c| c.attribute("directory"))
            .unwrap_or(DEFAULT_LOG_DIR);
        sites.push(Site {
            name: "IIS".into(),
            id: "central".into(),
            log_dir: join(dir, "W3SVC"),
            pools: Vec::new(),
        });
        return Ok(sites);
    }
    let Some(list) = child(host, "sites") else {
        return Ok(sites);
    };
    let default_dir = child(list, "siteDefaults")
        .and_then(|d| child(d, "logFile"))
        .and_then(|l| l.attribute("directory"))
        .unwrap_or(DEFAULT_LOG_DIR)
        .to_string();
    let default_pool = child(list, "applicationDefaults")
        .and_then(|d| d.attribute("applicationPool"))
        .unwrap_or("DefaultAppPool")
        .to_string();
    for site in list.children().filter(|n| n.has_tag_name("site")) {
        let (Some(name), Some(id)) = (site.attribute("name"), site.attribute("id")) else {
            continue;
        };
        let log_file = child(site, "logFile");
        if log_file.and_then(|l| l.attribute("enabled")) == Some("false") {
            continue;
        }
        let dir = log_file
            .and_then(|l| l.attribute("directory"))
            .unwrap_or(&default_dir);
        let mut pools: Vec<String> = site
            .children()
            .filter(|n| n.has_tag_name("application"))
            .map(|a| {
                a.attribute("applicationPool")
                    .unwrap_or(&default_pool)
                    .to_string()
            })
            .collect();
        pools.sort();
        pools.dedup();
        sites.push(Site {
            name: name.into(),
            id: id.into(),
            log_dir: join(dir, &format!("W3SVC{id}")),
            pools,
        });
    }
    Ok(sites)
}

/// The parts of an Event Log record the agent sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub channel: String,
    pub record_id: u64,
    pub provider: String,
    pub event_id: u32,
    pub level: u8,
    pub time_ns: u64,
    /// The event's data values, for when no message can be formatted.
    pub data: Vec<(String, String)>,
}

pub fn level_name(level: u8) -> &'static str {
    match level {
        1 => "critical",
        2 => "error",
        3 => "warning",
        5 => "debug",
        _ => "info",
    }
}

/// An `EvtRender(EvtRenderEventXml)` record.
pub fn event(xml: &str) -> Option<Event> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let system = doc.descendants().find(|n| n.has_tag_name("System"))?;
    let text = |tag: &str| {
        system
            .children()
            .find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text())
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    let provider = system
        .children()
        .find(|n| n.has_tag_name("Provider"))
        .and_then(|p| p.attribute("Name"))
        .unwrap_or_default()
        .to_string();
    let time = system
        .children()
        .find(|n| n.has_tag_name("TimeCreated"))
        .and_then(|t| t.attribute("SystemTime"))
        .unwrap_or_default();
    let data = doc
        .descendants()
        .filter(|n| n.has_tag_name("Data"))
        .filter_map(|d| {
            let value = d.text().unwrap_or_default().trim().to_string();
            (!value.is_empty())
                .then(|| (d.attribute("Name").unwrap_or_default().to_string(), value))
        })
        .collect();
    Some(Event {
        channel: text("Channel"),
        record_id: text("EventRecordID").parse().ok()?,
        provider,
        event_id: text("EventID").parse().unwrap_or(0),
        level: text("Level").parse().unwrap_or(4),
        time_ns: crate::logs::parse_time(time).unwrap_or(0),
        data,
    })
}

/// The line sent when the event's own message could not be formatted.
pub fn data_line(e: &Event) -> String {
    let mut out = String::new();
    for (i, (k, v)) in e.data.iter().enumerate() {
        let key = if k.is_empty() {
            format!("data{i}")
        } else {
            k.clone()
        };
        crate::iis::logfmt_pair(&mut out, &key, v);
    }
    if out.is_empty() {
        format!("event {} from {}", e.event_id, e.provider)
    } else {
        out
    }
}

/// The channels whose security events are sent, whatever their level: a
/// failed logon and a new service are "information" to Windows. Each has the
/// XPath condition that picks them. Of the successful logons only Remote
/// Desktop's (type 10) are read: a domain controller has thousands of others.
pub const SECURITY_WATCHES: &[(&str, &str)] = &[
    (
        "Security",
        "(System[EventID=1102 or EventID=4625 or EventID=4720 or EventID=4728 or EventID=4732 or EventID=4740 or EventID=4756] or (System[EventID=4624] and EventData[Data[@Name='LogonType']='10']))",
    ),
    ("System", "System[EventID=104 or EventID=7045]"),
    (
        "Microsoft-Windows-Windows Defender/Operational",
        "System[EventID=1116 or EventID=5001]",
    ),
];

/// The records of a watch after `last`.
pub fn watch_query(condition: &str, last: u64) -> String {
    format!("*[System[EventRecordID > {last}] and {condition}]")
}

/// Whether a group's SID stands for control over the machine or the domain:
/// Administrators, Remote Desktop Users, and Domain, Schema and Enterprise
/// Admins. Group names are translated, SIDs are not.
fn admin_group(sid: &str) -> bool {
    sid == "S-1-5-32-544"
        || sid == "S-1-5-32-555"
        || sid.starts_with("S-1-5-21-") && ["-512", "-518", "-519"].iter().any(|r| sid.ends_with(r))
}

/// A security event as one line with the same fields in every language, or
/// None for one nobody needs (a computer's own account).
pub fn security_line(e: &Event) -> Option<String> {
    let get = |name: &str| {
        e.data
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty() && *v != "-")
    };
    let user = get("TargetUserName");
    let ip = get("IpAddress").map(|v| v.strip_prefix("::ffff:").unwrap_or(v));
    let by = get("SubjectUserName");
    let (event, fields): (&str, Vec<(&str, Option<&str>)>) = match e.event_id {
        4624 | 4625 => {
            if user.is_none_or(|u| u.ends_with('$')) {
                return None;
            }
            let event = if e.event_id == 4625 {
                "login_failed"
            } else {
                "login"
            };
            let fields = vec![
                ("user", user),
                ("domain", get("TargetDomainName")),
                ("ip", ip),
                ("logon_type", get("LogonType")),
                ("from_host", get("WorkstationName")),
            ];
            (event, fields)
        }
        4740 => ("account_locked", vec![("user", user)]),
        4720 => ("account_created", vec![("user", user), ("by", by)]),
        4728 | 4732 | 4756 => {
            let event = if get("TargetSid").is_some_and(admin_group) {
                "admin_added"
            } else {
                "group_member_added"
            };
            let member = get("MemberName").or(get("MemberSid"));
            (event, vec![("member", member), ("group", user), ("by", by)])
        }
        7045 => (
            "service_installed",
            vec![
                ("service", get("ServiceName")),
                ("path", get("ImagePath")),
                ("account", get("AccountName")),
            ],
        ),
        104 | 1102 => ("log_cleared", vec![("log", get("Channel"))]),
        1116 => (
            "malware_found",
            vec![
                ("threat", get("Threat Name")),
                ("file", get("Path")),
                ("process", get("Process Name")),
            ],
        ),
        5001 => ("antivirus_off", vec![]),
        _ => return None,
    };
    let mut out = format!("event={event} event_id={}", e.event_id);
    for (key, value) in fields {
        if let Some(value) = value {
            crate::iis::logfmt_pair(&mut out, key, value);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_events_read_the_same_in_every_language() {
        let line = |event_id, data: &[(&str, &str)]| {
            security_line(&Event {
                channel: "Security".into(),
                record_id: 1,
                provider: "Microsoft-Windows-Security-Auditing".into(),
                event_id,
                level: 0,
                time_ns: 0,
                data: data
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            })
        };
        assert_eq!(
            line(
                4625,
                &[
                    ("SubjectUserName", "-"),
                    ("TargetUserName", "sapadm"),
                    ("TargetDomainName", "CORP"),
                    ("LogonType", "3"),
                    ("IpAddress", "::ffff:10.20.4.17"),
                    ("WorkstationName", "-"),
                ],
            )
            .as_deref(),
            Some("event=login_failed event_id=4625 user=sapadm domain=CORP ip=10.20.4.17 logon_type=3")
        );
        assert_eq!(line(4625, &[("TargetUserName", "WEB01$")]), None);
        let member = |sid| {
            line(
                4732,
                &[
                    ("MemberSid", "S-1-5-21-1-2-3-1105"),
                    ("TargetUserName", "Administratoren"),
                    ("TargetSid", sid),
                    ("SubjectUserName", "rian"),
                ],
            )
            .unwrap()
        };
        assert!(member("S-1-5-32-544").starts_with("event=admin_added event_id=4732 member=S-1-5-21-1-2-3-1105 group=Administratoren by=rian"));
        assert!(member("S-1-5-21-1-2-3-512").starts_with("event=admin_added"));
        assert!(member("S-1-5-21-1-2-3-1512").starts_with("event=group_member_added"));
        assert_eq!(
            line(
                7045,
                &[
                    ("ServiceName", "PSEXESVC"),
                    ("ImagePath", r"%SystemRoot%\PSEXESVC.exe"),
                ],
            )
            .as_deref(),
            Some(
                r#"event=service_installed event_id=7045 service=PSEXESVC path="%SystemRoot%\\PSEXESVC.exe""#
            )
        );
        assert_eq!(
            line(1102, &[]).as_deref(),
            Some("event=log_cleared event_id=1102")
        );
        assert_eq!(line(4688, &[]), None);
        assert_eq!(
            watch_query("System[EventID=7045]", 9),
            "*[System[EventRecordID > 9] and System[EventID=7045]]"
        );
    }

    fn vars(name: &str) -> Option<String> {
        (name.eq_ignore_ascii_case("SystemDrive")).then(|| "C:".to_string())
    }

    const CONFIG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<configuration>
  <system.applicationHost>
    <applicationPools>
      <add name="DefaultAppPool" />
      <add name="OrdersPool" managedRuntimeVersion="v4.0" />
    </applicationPools>
    <sites>
      <site name="Default Web Site" id="1">
        <application path="/">
          <virtualDirectory path="/" physicalPath="%SystemDrive%\inetpub\wwwroot" />
        </application>
      </site>
      <site name="orders" id="2" serverAutoStart="true">
        <application path="/" applicationPool="OrdersPool" />
        <application path="/admin" applicationPool="OrdersPool" />
        <logFile directory="D:\IISLogs" />
      </site>
      <site name="quiet" id="3">
        <logFile enabled="false" />
      </site>
      <siteDefaults>
        <logFile logFormat="W3C" directory="%SystemDrive%\inetpub\logs\LogFiles" />
      </siteDefaults>
      <applicationDefaults applicationPool="DefaultAppPool" />
    </sites>
  </system.applicationHost>
</configuration>"#;

    #[test]
    fn sites_and_their_log_directories() {
        let sites = iis_sites(CONFIG, &vars).unwrap();
        assert_eq!(
            sites,
            vec![
                Site {
                    name: "Default Web Site".into(),
                    id: "1".into(),
                    log_dir: PathBuf::from(r"C:\inetpub\logs\LogFiles\W3SVC1"),
                    pools: vec!["DefaultAppPool".into()],
                },
                Site {
                    name: "orders".into(),
                    id: "2".into(),
                    log_dir: PathBuf::from(r"D:\IISLogs\W3SVC2"),
                    pools: vec!["OrdersPool".into()],
                },
            ]
        );
    }

    #[test]
    fn a_central_log_is_one_source() {
        let config = r#"<configuration><system.applicationHost>
            <log centralLogFileMode="CentralW3C"><centralW3CLogFile directory="E:\logs" /></log>
            <sites><site name="a" id="1"/></sites></system.applicationHost></configuration>"#;
        let sites = iis_sites(config, &vars).unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].log_dir, PathBuf::from(r"E:\logs\W3SVC"));
    }

    #[test]
    fn unknown_variables_stay() {
        assert_eq!(expand_env(r"%Nope%\x 50%", &vars), r"%Nope%\x 50%");
        assert_eq!(expand_env(r"%systemdrive%\a", &vars), r"C:\a");
    }

    #[test]
    fn an_event_record() {
        let xml = r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event">
  <System>
    <Provider Name="Application Error" />
    <EventID Qualifiers="0">1000</EventID>
    <Level>2</Level>
    <TimeCreated SystemTime="2026-11-24T03:00:01.1234567Z" />
    <EventRecordID>52811</EventRecordID>
    <Channel>Application</Channel>
    <Computer>WEB01.corp.local</Computer>
  </System>
  <EventData>
    <Data>w3wp.exe</Data>
    <Data>10.0.17763.1</Data>
    <Data></Data>
  </EventData>
</Event>"#;
        let e = event(xml).unwrap();
        assert_eq!(e.channel, "Application");
        assert_eq!(e.record_id, 52811);
        assert_eq!(e.provider, "Application Error");
        assert_eq!(e.event_id, 1000);
        assert_eq!(level_name(e.level), "error");
        assert_eq!(e.time_ns, 1_795_489_201_123_456_700);
        assert_eq!(data_line(&e), "data0=w3wp.exe data1=10.0.17763.1");
    }
}
