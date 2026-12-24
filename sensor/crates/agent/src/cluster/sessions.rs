//! Who is connected to a MySQL or SQL Server database, and from where: a
//! `session` line for each user, program and client address, as they appear
//! and every ten minutes after that. PostgreSQL's query samples carry all
//! three already; MySQL's name no program, and SQL Server's (from
//! `dm_exec_query_stats`) neither user nor address, so the hub's detection
//! rules had nothing to go by.

use super::postgres::LogLine;
use std::collections::HashMap;

/// Under the 20 minutes the hub looks back for what a server is doing.
const REPEAT_EVERY: f64 = 600.0;
/// Bounds for a server where every connection looks new.
const MAX_LINES: usize = 200;
const MAX_KNOWN: usize = 5000;

/// The connections that share a user, a program and an address.
#[derive(Clone, Default)]
pub struct Group {
    pub database: String,
    pub user: String,
    pub app: String,
    /// The client's address as the server sees it, without the port.
    pub client: String,
    /// The machine name the client gives (SQL Server); it can say anything.
    pub client_host: String,
    pub count: f64,
}

/// When each group was last written.
#[derive(Default)]
pub struct Log(HashMap<(String, String, String), f64>);

impl Log {
    pub fn write(&mut self, groups: &[Group], now: f64, lines: &mut Vec<LogLine>) {
        self.0.retain(|_, at| now - *at < REPEAT_EVERY);
        let mut written = 0;
        for g in groups {
            let key = (g.user.clone(), g.app.clone(), g.client.clone());
            if g.user.is_empty()
                || written >= MAX_LINES
                || self.0.len() >= MAX_KNOWN
                || self.0.contains_key(&key)
            {
                continue;
            }
            self.0.insert(key, now);
            written += 1;
            let mut line = format!(
                "datname={:?} user={:?} app={:?} client={:?} backend_type=\"client backend\" sessions=\"{}\"",
                g.database, g.user, g.app, g.client, g.count
            );
            if !g.client_host.is_empty() {
                line += &format!(" client_host={:?}", g.client_host);
            }
            lines.push(LogLine {
                op: "session",
                time_ns: (now * 1e9) as u64,
                line,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(user: &str, client: &str) -> Group {
        Group {
            database: "erp".into(),
            user: user.into(),
            app: "bcp".into(),
            client: client.into(),
            count: 2.0,
            ..Group::default()
        }
    }

    #[test]
    fn a_session_is_written_when_it_appears_and_again_later() {
        let (mut log, mut lines) = (Log::default(), Vec::new());
        let web = group("CORP\\svc", "10.0.0.7");
        log.write(&[web.clone(), group("", "10.0.0.8")], 1000.0, &mut lines);
        log.write(std::slice::from_ref(&web), 1030.0, &mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].op, "session");
        assert_eq!(
            lines[0].line,
            r#"datname="erp" user="CORP\\svc" app="bcp" client="10.0.0.7" backend_type="client backend" sessions="2""#
        );
        log.write(
            &[web.clone(), group("CORP\\svc", "10.0.0.9")],
            1060.0,
            &mut lines,
        );
        assert_eq!(lines.len(), 2, "a new address is a new line");
        log.write(&[web], 1700.0, &mut lines);
        assert_eq!(lines.len(), 3, "written again after ten minutes");
    }

    #[test]
    fn a_flood_of_names_is_bounded() {
        let (mut log, mut lines) = (Log::default(), Vec::new());
        let many: Vec<Group> = (0..500).map(|i| group(&format!("u{i}"), "")).collect();
        log.write(&many, 1.0, &mut lines);
        assert_eq!(lines.len(), MAX_LINES);
    }
}
