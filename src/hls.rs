//! HLS playlists: choosing a quality from a master playlist, and rewriting a
//! media playlist so every segment (and key) goes through the local proxy.

use crate::http::join;

/// Pick a variant URI from a master playlist. `quality` is best, worst or a
/// height like 720 (falls back to the best when that height doesn't exist).
pub fn pick_variant(master: &str, quality: &str) -> Option<String> {
    let mut variants: Vec<(u64, u64, String)> = Vec::new(); // bandwidth, height, uri
    let mut lines = master.lines().map(str::trim);
    while let Some(l) = lines.next() {
        if let Some(attrs) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            let bw = attr(attrs, "BANDWIDTH").and_then(|v| v.parse().ok()).unwrap_or(0);
            let h = attr(attrs, "RESOLUTION").and_then(|r| r.split('x').nth(1)?.parse().ok()).unwrap_or(0);
            if let Some(uri) = lines.by_ref().find(|l| !l.is_empty() && !l.starts_with('#')) {
                variants.push((bw, h, uri.to_string()));
            }
        }
    }
    let best = variants.iter().max_by_key(|v| v.0)?;
    let pick = match quality {
        "worst" => variants.iter().min_by_key(|v| v.0)?,
        q => match q.parse::<u64>() {
            Ok(h) => variants.iter().find(|v| v.1 == h).unwrap_or(best),
            Err(_) => best,
        },
    };
    Some(pick.2.clone())
}

fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    // attributes are comma separated, but quoted values may contain commas
    let mut rest = attrs;
    while !rest.is_empty() {
        let (k, after) = rest.split_once('=')?;
        let (v, next) = if let Some(q) = after.strip_prefix('"') {
            let end = q.find('"')?;
            (&q[..end], q[end + 1..].trim_start_matches(','))
        } else {
            match after.split_once(',') {
                Some((v, n)) => (v, n),
                None => (after, ""),
            }
        };
        if k.trim() == name {
            return Some(v);
        }
        rest = next;
    }
    None
}

/// Rewrite a media playlist: each segment and URI="..." becomes
/// `{proxy}{n}.ts`, numbered from 1. Returns the new playlist and the
/// original absolute URLs in the same order.
pub fn rewrite(media: &str, playlist_url: &str, proxy: &str) -> (String, Vec<String>) {
    let urls = entries(media, playlist_url);
    let map: Vec<usize> = (1..=urls.len()).collect();
    (rewrite_mapped(media, proxy, &map), urls)
}

/// The absolute URLs a media playlist points to (keys and segments), in order.
pub fn entries(media: &str, playlist_url: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for l in media.lines().map(|l| l.trim_end_matches('\r')) {
        if l.trim().is_empty() {
            continue;
        }
        if l.starts_with('#') {
            if let Some(i) = l.find("URI=\"") {
                let start = i + 5;
                if let Some(len) = l[start..].find('"') {
                    urls.push(join(playlist_url, &l[start..start + len]));
                }
            }
        } else {
            urls.push(join(playlist_url, l.trim()));
        }
    }
    urls
}

/// Like `rewrite`, but entry k (from `entries`) becomes `{proxy}{map[k]}.ts`.
pub fn rewrite_mapped(media: &str, proxy: &str, map: &[usize]) -> String {
    let mut k = 0;
    let mut out = String::new();
    for l in media.lines().map(|l| l.trim_end_matches('\r')) {
        if l.trim().is_empty() {
            continue;
        }
        if l.starts_with('#') {
            if let Some(i) = l.find("URI=\"") {
                let start = i + 5;
                if let Some(len) = l[start..].find('"') {
                    out.push_str(&format!("{}{}{}.ts{}\n", &l[..start], proxy, map[k], &l[start + len..]));
                    k += 1;
                    continue;
                }
            }
            out.push_str(l);
            out.push('\n');
        } else {
            out.push_str(&format!("{proxy}{}.ts\n", map[k]));
            k += 1;
        }
    }
    out
}

/// Video and audio as two playlists: the segment numbers for each, alternating
/// (video 1, audio 1, video 2, ...) so a player that reads both stays close to
/// one position in the proxy's buffer. Returns (video map, audio map, urls).
pub fn interleave(video: &[String], audio: &[String]) -> (Vec<usize>, Vec<usize>, Vec<String>) {
    let (mut vm, mut am, mut urls) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..video.len().max(audio.len()) {
        if let Some(u) = video.get(i) {
            urls.push(u.clone());
            vm.push(urls.len());
        }
        if let Some(u) = audio.get(i) {
            urls.push(u.clone());
            am.push(urls.len());
        }
    }
    (vm, am, urls)
}

/// Some streams keep the audio apart from the video: the master playlist lists
/// one `#EXT-X-MEDIA:TYPE=AUDIO` entry per language, and the video variants
/// have no sound. Pick the audio playlist for `mode`: English for the dub,
/// the default track (Japanese) for the sub. None when the audio is in the
/// video itself.
pub fn pick_audio(master: &str, mode: &str) -> Option<String> {
    let mut tracks: Vec<(String, bool, String)> = Vec::new(); // uri, default, language
    for l in master.lines().map(str::trim) {
        if let Some(attrs) = l.strip_prefix("#EXT-X-MEDIA:") {
            if attr(attrs, "TYPE") != Some("AUDIO") {
                continue;
            }
            let Some(uri) = attr(attrs, "URI") else { continue };
            let lang = attr(attrs, "LANGUAGE").unwrap_or("").to_ascii_lowercase();
            tracks.push((uri.to_string(), attr(attrs, "DEFAULT") == Some("YES"), lang));
        }
    }
    let english = |lang: &str| lang == "en" || lang.starts_with("en-") || lang == "eng";
    let japanese = |lang: &str| lang == "ja" || lang == "jpn";
    let want: Option<&(String, bool, String)> = if mode == "dub" {
        tracks.iter().find(|t| english(&t.2))
    } else {
        tracks.iter().find(|t| t.1).or_else(|| tracks.iter().find(|t| japanese(&t.2)))
    };
    want.or_else(|| tracks.iter().find(|t| t.1)).or(tracks.first()).map(|t| t.0.clone())
}

/// The video playlist and the audio playlist to play together (see
/// `pick_audio`), as absolute URLs. None when the audio is in the video.
pub fn split_streams(master: &str, master_url: &str, quality: &str, mode: &str) -> Option<(String, String)> {
    let audio = pick_audio(master, mode)?;
    let video = pick_variant(master, quality)?;
    Some((join(master_url, &video), join(master_url, &audio)))
}

/// The absolute URLs of a media playlist's segments.
pub fn segments(media: &str, playlist_url: &str) -> Vec<String> {
    media.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| join(playlist_url, l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1,mp4a\"\n360/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720\n720/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080\n1080/index.m3u8\n";

    #[test]
    fn variants() {
        assert_eq!(pick_variant(MASTER, "best").unwrap(), "1080/index.m3u8");
        assert_eq!(pick_variant(MASTER, "worst").unwrap(), "360/index.m3u8");
        assert_eq!(pick_variant(MASTER, "720").unwrap(), "720/index.m3u8");
        assert_eq!(pick_variant(MASTER, "480").unwrap(), "1080/index.m3u8");
        assert_eq!(pick_variant("#EXTM3U\n#EXTINF:4,\na.ts\n", "best"), None);
    }

    #[test]
    fn segment_list() {
        assert_eq!(segments("#EXTM3U\n#EXTINF:4,\na.ts\n\n#EXTINF:4,\n/b.ts\n", "https://h/x/i.m3u8"), ["https://h/x/a.ts", "https://h/b.ts"]);
    }

    #[test]
    fn rewrites() {
        let media = "#EXTM3U\r\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\r\n#EXTINF:4.0,\r\nseg1.ts\r\n\r\n#EXTINF:4.0,\r\n/abs/seg2.ts\r\n#EXT-X-ENDLIST\r\n";
        let (out, urls) = rewrite(media, "https://cdn/a/b/index.m3u8?t=1", "http://127.0.0.1:8642/7/");
        assert_eq!(urls, ["https://cdn/a/b/key.bin", "https://cdn/a/b/seg1.ts", "https://cdn/abs/seg2.ts"]);
        assert_eq!(
            out,
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"http://127.0.0.1:8642/7/1.ts\"\n#EXTINF:4.0,\nhttp://127.0.0.1:8642/7/2.ts\n#EXTINF:4.0,\nhttp://127.0.0.1:8642/7/3.ts\n#EXT-X-ENDLIST\n"
        );
    }

    const MULTI: &str = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Japanese\",DEFAULT=YES,AUTOSELECT=YES,LANGUAGE=\"ja\",CHANNELS=\"2\",URI=\"audio/ja/index.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",DEFAULT=NO,AUTOSELECT=NO,LANGUAGE=\"en\",CHANNELS=\"2\",URI=\"audio/en/index.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"German\",DEFAULT=NO,LANGUAGE=\"de\",URI=\"audio/de/index.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=5500000,RESOLUTION=1920x1080,CODECS=\"avc1.4d401f,mp4a.40.2\",AUDIO=\"aac\"\nindex-f1.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"aac\"\nindex-f3.m3u8\n";

    #[test]
    fn audio_tracks() {
        assert_eq!(pick_audio(MULTI, "sub").unwrap(), "audio/ja/index.m3u8");
        assert_eq!(pick_audio(MULTI, "dub").unwrap(), "audio/en/index.m3u8");
        // no English track: the dub falls back to the default track
        let no_en = MULTI.replace("LANGUAGE=\"en\"", "LANGUAGE=\"fr\"");
        assert_eq!(pick_audio(&no_en, "dub").unwrap(), "audio/ja/index.m3u8");
        // audio inside the video: nothing to pick
        assert_eq!(pick_audio(MASTER, "dub"), None);
        let (v, a) = split_streams(MULTI, "https://cdn/x/master.m3u8?token=1", "best", "dub").unwrap();
        assert_eq!((v.as_str(), a.as_str()), ("https://cdn/x/index-f1.m3u8", "https://cdn/x/audio/en/index.m3u8"));
        assert_eq!(split_streams(MASTER, "https://cdn/x/master.m3u8", "best", "sub"), None);
    }

    #[test]
    fn video_and_audio_interleaved() {
        let v: Vec<String> = ["v1", "v2", "v3"].iter().map(|s| s.to_string()).collect();
        let a: Vec<String> = ["a1", "a2"].iter().map(|s| s.to_string()).collect();
        let (vm, am, urls) = interleave(&v, &a);
        assert_eq!(vm, [1, 3, 5]);
        assert_eq!(am, [2, 4]);
        assert_eq!(urls, ["v1", "a1", "v2", "a2", "v3"]);
        let media = "#EXTM3U\n#EXTINF:4,\nx.ts\n#EXTINF:4,\ny.ts\n";
        assert_eq!(rewrite_mapped(media, "http://p/7/", &[2, 4]), "#EXTM3U\n#EXTINF:4,\nhttp://p/7/2.ts\n#EXTINF:4,\nhttp://p/7/4.ts\n");
    }
}
