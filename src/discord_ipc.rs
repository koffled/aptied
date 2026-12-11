use std::env;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;

pub const DISCORD_APP_ID: &str = "1580066161456844934";

#[derive(Debug, Clone, Serialize)]
pub struct DiscordTimestamps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordAssets {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordActivity {
    #[serde(rename = "type")]
    pub activity_type: u8, // 2 = Listening
    pub details: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<DiscordTimestamps>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assets: Option<DiscordAssets>,
}

pub struct DiscordIpcClient {
    stream: Option<UnixStream>,
    nonce_counter: u64,
}

impl DiscordIpcClient {
    pub fn new() -> Self {
        Self {
            stream: None,
            nonce_counter: 1,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    fn candidate_sockets() -> Vec<PathBuf> {
        let mut dirs = vec![PathBuf::from("/tmp")];
        if let Ok(tmpdir) = env::var("TMPDIR") {
            dirs.insert(0, PathBuf::from(tmpdir));
        }

        let mut paths = Vec::with_capacity(dirs.len() * 10);
        for dir in dirs {
            for i in 0..10 {
                paths.push(dir.join(format!("discord-ipc-{i}")));
            }
        }
        paths
    }

    pub fn ensure_connected(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }

        for path in Self::candidate_sockets() {
            if !path.exists() {
                continue;
            }
            if let Ok(mut stream) = UnixStream::connect(&path) {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

                let handshake = json!({
                    "v": 1,
                    "client_id": DISCORD_APP_ID
                });

                if Self::write_frame(&mut stream, 0, &handshake.to_string()).is_ok() {
                    let _ = Self::read_frame(&mut stream);
                    self.stream = Some(stream);
                    return true;
                }
            }
        }
        false
    }

    pub fn set_activity(&mut self, activity: Option<&DiscordActivity>) -> bool {
        if !self.ensure_connected() {
            return false;
        }

        let nonce = self.next_nonce();
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": process::id(),
                "activity": activity
            },
            "nonce": nonce
        });

        let Some(stream) = self.stream.as_mut() else {
            return false;
        };

        if Self::write_frame(stream, 1, &payload.to_string()).is_err() {
            self.stream = None;
            return false;
        }

        // Drain ACK frame non-blockingly so socket buffer never fills
        let _ = Self::read_frame(stream);
        true
    }

    fn next_nonce(&mut self) -> String {
        self.nonce_counter += 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("aptied-{}-{}", now, self.nonce_counter)
    }

    fn write_frame(stream: &mut UnixStream, opcode: u32, json_str: &str) -> std::io::Result<()> {
        let bytes = json_str.as_bytes();
        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(&opcode.to_le_bytes());
        header[4..8].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        stream.write_all(&header)?;
        stream.write_all(bytes)?;
        stream.flush()
    }

    fn read_frame(stream: &mut UnixStream) -> std::io::Result<String> {
        let mut header = [0u8; 8];
        stream.read_exact(&mut header)?;
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if len > 1024 * 256 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "IPC frame too large",
            ));
        }
        let mut buf = vec![0u8; len];
        stream.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

