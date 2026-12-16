use std::{io, process::Stdio, time::Duration};

use artemis_config::JournalLogSource;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStdout, Command},
    time::{Instant, timeout_at},
};

struct Stream {
    child: Child,
    reader: BufReader<ChildStdout>,
    partial: Vec<u8>,
    discarding: bool,
}

#[derive(Default)]
pub(crate) struct Journal {
    stream: Option<Stream>,
    position: Option<Position>,
    retry_at: Option<Instant>,
    durable: bool,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) enum Position {
    Cursor(String),
    Since(u64),
}

impl Position {
    pub fn valid(&self) -> bool {
        match self {
            Self::Cursor(cursor) => {
                !cursor.is_empty() && cursor.len() <= 4096 && !cursor.chars().any(char::is_control)
            }
            Self::Since(micros) => *micros != 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct Batch {
    pub entries: Vec<Entry>,
    pub discarded: u64,
    pub disconnected: bool,
}

#[derive(Deserialize)]
pub(crate) struct Entry {
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    timestamp: String,
    #[serde(rename = "MESSAGE")]
    pub message: Option<String>,
    #[serde(rename = "PRIORITY")]
    pub priority: Option<String>,
}

impl Entry {
    pub fn timestamp_ns(&self) -> Option<u64> {
        let nanos = self.timestamp.parse::<i64>().ok()?.checked_mul(1_000)?;
        u64::try_from(nanos).ok().filter(|time| *time > 0)
    }
}

impl Journal {
    pub fn durable(position: Option<Position>) -> Self {
        Self {
            position,
            durable: true,
            ..Self::default()
        }
    }

    pub fn position(&self) -> Option<&Position> {
        self.position.as_ref()
    }

    fn open(&self, source: &JournalLogSource) -> io::Result<Stream> {
        let mut command = Command::new("/usr/bin/journalctl");
        command
            .env_clear()
            .env("LC_ALL", "C")
            .arg("--follow")
            .arg("--quiet")
            .arg("--no-pager")
            .arg("--output=json")
            .arg("--output-fields=MESSAGE,PRIORITY")
            .arg(if self.position.is_some() || source.from_beginning {
                "--lines=all"
            } else {
                "--lines=0"
            });
        if self.durable {
            command.arg("--boot=all");
        }
        match &self.position {
            Some(Position::Cursor(cursor)) => {
                command.arg(format!("--after-cursor={cursor}"));
            }
            Some(Position::Since(micros)) => {
                command.arg(format!(
                    "--since=@{}.{:06}",
                    micros / 1_000_000,
                    micros % 1_000_000
                ));
            }
            None => {}
        }
        let mut child = command
            .arg(format!("_SYSTEMD_UNIT={}", source.unit))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("journal output unavailable"))?;
        Ok(Stream {
            child,
            reader: BufReader::new(stdout),
            partial: Vec::new(),
            discarding: false,
        })
    }

    pub async fn read(
        &mut self,
        source: &JournalLogSource,
        max_line: usize,
        max_records: usize,
    ) -> io::Result<Batch> {
        if self.stream.is_none() {
            if self.retry_at.is_some_and(|time| Instant::now() < time) {
                return Ok(Batch {
                    disconnected: true,
                    ..Batch::default()
                });
            }
            self.retry_at = Some(Instant::now() + Duration::from_secs(1));
            self.stream = Some(self.open(source)?);
        }
        let Some(stream) = &mut self.stream else {
            return Err(io::Error::other("journal output unavailable"));
        };
        let deadline = Instant::now() + Duration::from_millis(10);
        let mut batch = Batch::default();
        let mut budget = max_records * (max_line + 1);
        for _ in 0..max_records {
            let before = stream.partial.len();
            let limit = budget.min(max_line + 1 - before);
            if limit == 0 {
                break;
            }
            let result = timeout_at(
                deadline,
                (&mut stream.reader)
                    .take(limit as u64)
                    .read_until(b'\n', &mut stream.partial),
            )
            .await;
            budget -= stream.partial.len() - before;
            match result {
                Ok(Ok(0)) | Ok(Err(_)) => {
                    batch.discarded += u64::from(!stream.partial.is_empty());
                    batch.disconnected = true;
                    break;
                }
                _ if stream.partial.last() == Some(&b'\n') => {
                    if !std::mem::take(&mut stream.discarding) {
                        match serde_json::from_slice::<Entry>(&stream.partial) {
                            Ok(entry) => {
                                let position = Position::Cursor(entry.cursor.clone());
                                if position.valid() {
                                    self.position = Some(position);
                                    batch.entries.push(entry);
                                } else {
                                    batch.discarded += 1;
                                }
                            }
                            _ => batch.discarded += 1,
                        }
                    }
                    stream.partial.clear();
                }
                _ if stream.partial.len() > max_line => {
                    batch.discarded += u64::from(!stream.discarding);
                    stream.partial.clear();
                    stream.discarding = true;
                }
                Err(_) => break,
                _ => {}
            }
        }
        if batch.disconnected {
            let _ = stream.child.start_kill();
            self.stream = None;
            self.retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
        Ok(batch)
    }
}
