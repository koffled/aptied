use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use objc2_foundation::{NSData, NSString, NSURL};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CACHE_VERSION: u32 = 2;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolvedArtwork {
    pub album_url: Option<String>,
    pub artist_url: Option<String>,
    #[serde(skip)]
    pub album_bytes: Option<Vec<u8>>,
    #[serde(skip)]
    pub artist_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheEnvelope {
    version: u32,
    entries: HashMap<String, ResolvedArtwork>,
}

#[derive(Clone)]
pub struct ArtworkCache {
    inner: Arc<Mutex<HashMap<String, ResolvedArtwork>>>,
    cache_path: PathBuf,
}

fn cache_key(artist: &str, album: &str, title: &str) -> String {
    let a = artist.trim().to_lowercase();
    let alb = album.trim().to_lowercase();
    if alb.is_empty() {
        format!("{a}::track::{}", title.trim().to_lowercase())
    } else {
        format!("{a}::{alb}")
    }
}

impl ArtworkCache {
    pub fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let dir = PathBuf::from(home).join("Library/Caches/com.aptied.app");
        let _ = fs::create_dir_all(&dir);
        let cache_path = dir.join("artwork_cache.json");

        let map = fs::read_to_string(&cache_path)
            .ok()
            .and_then(|s| serde_json::from_str::<CacheEnvelope>(&s).ok())
            .filter(|env| env.version == CACHE_VERSION)
            .map(|env| env.entries)
            .unwrap_or_default();

        Self {
            inner: Arc::new(Mutex::new(map)),
            cache_path,
        }
    }

    pub fn get(&self, artist: &str, album: &str, title: &str) -> Option<ResolvedArtwork> {
        let key = cache_key(artist, album, title);
        self.inner.lock().ok()?.get(&key).cloned()
    }

    pub fn resolve_async<F>(&self, artist: String, album: String, title: String, on_done: F)
    where
        F: FnOnce(ResolvedArtwork) + Send + 'static,
    {
        let key = cache_key(&artist, &album, &title);
        let existing = self.get(&artist, &album, &title);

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

            if resolved.album_url.is_some() || resolved.artist_url.is_some() {
                if let Ok(mut guard) = cache.inner.lock() {
                    guard.insert(key, resolved.clone());
                    let envelope = CacheEnvelope {
                        version: CACHE_VERSION,
                        entries: guard.clone(),
                    };
                    if let Ok(json) = serde_json::to_string_pretty(&envelope) {
                        let _ = fs::write(&cache.cache_path, json);
                    }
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

fn normalize_text(input: &str) -> String {
    let lowered = input
        .to_lowercase()
        .replace('\'', "")
        .replace('\u{2019}', "")
        .replace('&', " and ");
    let cleaned: String = lowered
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len())
        .position(|window| window.eq_ignore_ascii_case(n))
}

fn extract_primary_artist(artist: &str) -> String {
    let mut cut = artist.len();
    for sep in [" feat. ", " ft. ", " featuring ", " with ", " x ", ",", "&"] {
        if let Some(idx) = find_ignore_ascii_case(artist, sep) {
            if idx < cut {
                cut = idx;
            }
        }
    }
    let res = artist[..cut].trim();
    if res.is_empty() {
        artist.trim().to_string()
    } else {
        res.to_string()
    }
}

fn strip_edition_suffix(input: &str) -> String {
    const EDITION_KEYWORDS: &[&str] = &[
        "deluxe",
        "edition",
        "remaster",
        "explicit",
        "clean",
        "bonus",
        "version",
        "anniversary",
        "expanded",
        "special",
        "standard",
        "complete",
        "mono",
        "stereo",
        "soundtrack",
        "ost",
        "single",
        "ep",
    ];

    let mut cur = input.trim().to_string();
    loop {
        let mut changed = false;
        for suffix in [" - single", " - ep"] {
            if cur.len() >= suffix.len()
                && cur.as_bytes()[cur.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
            {
                cur.truncate(cur.len() - suffix.len());
                cur = cur.trim().to_string();
                changed = true;
                break;
            }
        }
        if changed {
            continue;
        }

        let open_ch = if cur.ends_with(')') {
            Some('(')
        } else if cur.ends_with(']') {
            Some('[')
        } else {
            None
        };

        if let Some(open) = open_ch {
            if let Some(idx) = cur.rfind(open) {
                let inner = cur[idx + 1..cur.len() - 1].to_lowercase();
                if EDITION_KEYWORDS.iter().any(|k| inner.contains(k)) {
                    cur.truncate(idx);
                    cur = cur.trim().to_string();
                    changed = true;
                }
            }
        }

        if !changed {
            break;
        }
    }
    cur
}

fn token_overlap_ratio(a: &str, b: &str) -> f64 {
    let ta: Vec<&str> = a.split_whitespace().collect();
    let tb: Vec<&str> = b.split_whitespace().collect();
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let matches = ta.iter().filter(|t| tb.contains(t)).count();
    matches as f64 / ta.len().max(tb.len()) as f64
}

fn score_itunes_result(
    item: &Value,
    norm_artist: &str,
    norm_primary: &str,
    norm_album: &str,
    norm_core_album: &str,
    norm_title: &str,
) -> Option<(i32, String)> {
    let cand_artist_raw = item.get("artistName")?.as_str()?;
    let art_100 = item.get("artworkUrl100")?.as_str()?;
    let cand_album_raw = item
        .get("collectionName")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let cand_track_raw = item
        .get("trackName")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let cand_artist = normalize_text(cand_artist_raw);
    let cand_primary = normalize_text(&extract_primary_artist(cand_artist_raw));
    let cand_album = normalize_text(cand_album_raw);
    let cand_core_album = normalize_text(&strip_edition_suffix(cand_album_raw));
    let cand_track = normalize_text(cand_track_raw);

    // Mandatory artist match gate so unrelated catalog hits are never accepted
    let mut score = if !norm_artist.is_empty()
        && (cand_artist == norm_artist || cand_primary == norm_artist)
    {
        100
    } else if !norm_primary.is_empty()
        && (cand_artist == norm_primary || cand_primary == norm_primary)
    {
        90
    } else if norm_primary.len() >= 3
        && (cand_artist.contains(norm_primary) || norm_primary.contains(&cand_artist))
    {
        65
    } else if token_overlap_ratio(norm_primary, &cand_artist) >= 0.6 {
        45
    } else {
        return None;
    };

    if !norm_album.is_empty() {
        if cand_album == norm_album {
            score += 90;
        } else if !norm_core_album.is_empty() && cand_core_album == norm_core_album {
            score += 80;
        } else if norm_core_album.len() >= 3
            && (cand_core_album.contains(norm_core_album)
                || norm_core_album.contains(&cand_core_album))
        {
            score += 55;
        } else if token_overlap_ratio(norm_core_album, &cand_core_album) >= 0.5 {
            score += 30;
        } else if !cand_album.is_empty() {
            score -= 20;
        }
    }

    if !norm_title.is_empty() {
        if cand_track == norm_title {
            score += 50;
        } else if norm_title.len() >= 4
            && (cand_track.contains(norm_title) || norm_title.contains(&cand_track))
        {
            score += 30;
        } else if token_overlap_ratio(norm_title, &cand_track) >= 0.6 {
            score += 20;
        }
    }

    Some((score, art_100.replace("100x100bb", "600x600bb")))
}

fn search_itunes_best(
    query: &str,
    entity: &str,
    norm_artist: &str,
    norm_primary: &str,
    norm_album: &str,
    norm_core_album: &str,
    norm_title: &str,
) -> Option<(i32, String)> {
    let url = format!(
        "https://itunes.apple.com/search?term={}&entity={}&limit=10",
        percent_encode(query),
        entity
    );
    let json = http_get_json(&url)?;
    let results = json["results"].as_array()?;

    results
        .iter()
        .filter_map(|item| {
            score_itunes_result(
                item,
                norm_artist,
                norm_primary,
                norm_album,
                norm_core_album,
                norm_title,
            )
        })
        .max_by_key(|(score, _)| *score)
}

fn update_best(best: &mut Option<(i32, String)>, cand: Option<(i32, String)>) -> bool {
    if let Some((score, url)) = cand {
        if best.as_ref().map_or(true, |(b_score, _)| score > *b_score) {
            *best = Some((score, url));
        }
    }
    best.as_ref().map_or(false, |(s, _)| *s >= 170)
}

fn fetch_itunes_album_art(artist: &str, album: &str, title: &str) -> Option<String> {
    let primary_artist = extract_primary_artist(artist);
    let core_album = strip_edition_suffix(album);

    let norm_artist = normalize_text(artist);
    let norm_primary = normalize_text(&primary_artist);
    let norm_album = normalize_text(album);
    let norm_core_album = normalize_text(&core_album);
    let norm_title = normalize_text(title);

    let mut best: Option<(i32, String)> = None;

    if !album.trim().is_empty() {
        let q1 = format!("{} {}", artist.trim(), album.trim());
        if update_best(
            &mut best,
            search_itunes_best(
                &q1,
                "album",
                &norm_artist,
                &norm_primary,
                &norm_album,
                &norm_core_album,
                &norm_title,
            ),
        ) {
            return best.map(|(_, u)| u);
        }

        if !core_album.is_empty() && core_album.trim() != album.trim() {
            let q2 = format!("{} {}", primary_artist, core_album);
            if update_best(
                &mut best,
                search_itunes_best(
                    &q2,
                    "album",
                    &norm_artist,
                    &norm_primary,
                    &norm_album,
                    &norm_core_album,
                    &norm_title,
                ),
            ) {
                return best.map(|(_, u)| u);
            }
        }
    }

    if !title.trim().is_empty() {
        let q3 = format!("{} {}", primary_artist, title.trim());
        if update_best(
            &mut best,
            search_itunes_best(
                &q3,
                "song",
                &norm_artist,
                &norm_primary,
                &norm_album,
                &norm_core_album,
                &norm_title,
            ),
        ) {
            return best.map(|(_, u)| u);
        }
    }

    if !core_album.is_empty() {
        let q4 = format!("{} {}", primary_artist, core_album);
        update_best(
            &mut best,
            search_itunes_best(
                &q4,
                "song",
                &norm_artist,
                &norm_primary,
                &norm_album,
                &norm_core_album,
                &norm_title,
            ),
        );
    }

    best.map(|(_, url)| url)
}

fn fetch_deezer_artist_art(artist: &str) -> Option<String> {
    let primary_artist = extract_primary_artist(artist);
    let norm_primary = normalize_text(&primary_artist);

    let url = format!(
        "https://api.deezer.com/search/artist?q={}&limit=5",
        percent_encode(&primary_artist)
    );
    let json = http_get_json(&url)?;
    let results = json["data"].as_array()?;

    let best = results
        .iter()
        .find(|item| {
            item.get("name")
                .and_then(|v| v.as_str())
                .map(|n| normalize_text(n) == norm_primary)
                .unwrap_or(false)
        })
        .or_else(|| results.first())?;

    best.get("picture_medium")
        .or_else(|| best.get("picture_big"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}
