use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use objc2_foundation::{NSData, NSString, NSURL};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolvedArtwork {
    pub album_url: Option<String>,
    pub artist_url: Option<String>,
    #[serde(skip)]
    pub album_bytes: Option<Vec<u8>>,
    #[serde(skip)]
    pub artist_bytes: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct ArtworkCache {
    inner: Arc<Mutex<HashMap<String, ResolvedArtwork>>>,
    cache_path: PathBuf,
}

impl ArtworkCache {
    pub fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let dir = PathBuf::from(home).join("Library/Caches/com.aptied.app");
        let _ = fs::create_dir_all(&dir);
        let cache_path = dir.join("artwork_cache.json");

        let map = fs::read_to_string(&cache_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        Self {
            inner: Arc::new(Mutex::new(map)),
            cache_path,
        }
    }

    pub fn get(&self, artist: &str, album: &str) -> Option<ResolvedArtwork> {
        let key = format!("{}::{}", artist.to_lowercase(), album.to_lowercase());
        self.inner.lock().ok()?.get(&key).cloned()
    }

    pub fn resolve_async<F>(&self, artist: String, album: String, title: String, on_done: F)
    where
        F: FnOnce(ResolvedArtwork) + Send + 'static,
    {
        let key = format!("{}::{}", artist.to_lowercase(), album.to_lowercase());
        let existing = self.get(&artist, &album);

        if let Some(ref cached) = existing {
            if cached.album_bytes.is_some() || cached.album_url.is_none() {
                on_done(cached.clone());
                return;
            }
        }

        let cache = self.clone();
        thread::spawn(move || {
            let (album_url, artist_url) = if let Some(c) = existing {
                (c.album_url, c.artist_url)
            } else {
                (
                    fetch_itunes_album_art(&artist, &album, &title),
                    fetch_deezer_artist_art(&artist),
                )
            };

            let album_bytes = album_url.as_deref().and_then(http_get_bytes);
            let artist_bytes = artist_url.as_deref().and_then(http_get_bytes);

            let resolved = ResolvedArtwork {
                album_url,
                artist_url,
                album_bytes,
                artist_bytes,
            };

            if let Ok(mut guard) = cache.inner.lock() {
                guard.insert(key, resolved.clone());
                if let Ok(json) = serde_json::to_string_pretty(&*guard) {
                    let _ = fs::write(&cache.cache_path, json);
                }
            }
            on_done(resolved);
        });
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn http_get_bytes(url_str: &str) -> Option<Vec<u8>> {
    let ns_url = NSURL::URLWithString(&NSString::from_str(url_str))?;
    let data = NSData::dataWithContentsOfURL(&ns_url)?;
    Some(data.to_vec())
}

fn http_get_json(url_str: &str) -> Option<Value> {
    let bytes = http_get_bytes(url_str)?;
    serde_json::from_slice(&bytes).ok()
}

fn fetch_itunes_album_art(artist: &str, album: &str, title: &str) -> Option<String> {
    let query = if album.is_empty() {
        format!("{artist} {title}")
    } else {
        format!("{artist} {album}")
    };
    let url = format!(
        "https://itunes.apple.com/search?term={}&entity=song&limit=3",
        percent_encode(&query)
    );
    let json = http_get_json(&url)?;
    let art_100 = json["results"]
        .as_array()?
        .first()?
        .get("artworkUrl100")?
        .as_str()?;
    Some(art_100.replace("100x100bb", "600x600bb"))
}

fn fetch_deezer_artist_art(artist: &str) -> Option<String> {
    let primary_artist = artist
        .split(&[',', '&'][..])
        .next()
        .unwrap_or(artist)
        .split(" feat.")
        .next()
        .unwrap_or(artist)
        .trim();

    let url = format!(
        "https://api.deezer.com/search/artist?q={}&limit=1",
        percent_encode(primary_artist)
    );
    let json = http_get_json(&url)?;
    let first = json["data"].as_array()?.first()?;
    first
        .get("picture_medium")
        .or_else(|| first.get("picture_big"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}
