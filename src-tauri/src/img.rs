//! `img://` protocol: serves remote art and local pictures resized to the size actually displayed,
//! cached on disk. Never upscales: an image smaller than the request is served as-is.
//! URLs: http://img.localhost/t?w=300&u=<remote url>   http://img.localhost/f?w=1920&p=<local path>

use std::{fs, path::PathBuf, sync::OnceLock};
use tokio::sync::Semaphore;

static LIMIT: OnceLock<Semaphore> = OnceLock::new();

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query(uri: &str) -> (String, std::collections::HashMap<String, String>) {
    let no_scheme = uri.splitn(2, "://").nth(1).unwrap_or(uri);
    let path_q = no_scheme.splitn(2, '/').nth(1).unwrap_or("");
    let (path, q) = path_q.split_once('?').unwrap_or((path_q, ""));
    let map = q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), pct_decode(v))).collect();
    (path.to_string(), map)
}

fn mime(b: &[u8]) -> &'static str {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) { "image/png" } else if b.starts_with(b"RIFF") { "image/webp" } else if b.starts_with(b"GIF8") { "image/gif" } else if b.starts_with(b"BM") { "image/bmp" } else { "image/jpeg" }
}

const PIC_EXT: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif"];

/// Disk cache: at most this much, the pictures unused for the longest time go first.
const CACHE_MAX: u64 = 200 * 1024 * 1024;
static WRITTEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Trims the cache down to 80 % of `max`. A file's date is the last day it was used (see `serve`).
fn trim(cache: &std::path::Path, max: u64) {
    let mut l: Vec<(std::time::SystemTime, u64, PathBuf)> = fs::read_dir(cache).into_iter().flatten().flatten()
        .filter_map(|e| { let m = e.metadata().ok().filter(|m| m.is_file())?; Some((m.modified().ok()?, m.len(), e.path())) }).collect();
    let mut total: u64 = l.iter().map(|x| x.1).sum();
    if total <= max {
        return;
    }
    l.sort_unstable();
    for (_, n, p) in l {
        if total <= max / 5 * 4 {
            break;
        }
        if fs::remove_file(p).is_ok() {
            total -= n;
        }
    }
}

/// Every 20 MB written, and once at start.
fn written(cache: &std::path::Path, n: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let before = WRITTEN.fetch_add(n + 1, Relaxed);
    if before == 0 || before / (20 << 20) != (before + n + 1) / (20 << 20) {
        let c = cache.to_path_buf();
        std::thread::spawn(move || trim(&c, CACHE_MAX));
    }
}

/// Returns (bytes, mime, status).
pub async fn serve(cache: PathBuf, http: reqwest::Client, uri: String) -> (Vec<u8>, &'static str, u16) {
    let (path, q) = query(&uri);
    let w: u32 = q.get("w").and_then(|v| v.parse().ok()).unwrap_or(0).clamp(0, 3840);
    let (src, remote) = match path.as_str() {
        "t" => (q.get("u").cloned().unwrap_or_default(), true),
        "f" => (q.get("p").cloned().unwrap_or_default(), false),
        _ => return (vec![], "text/plain", 404),
    };
    if src.is_empty() || (remote && !src.starts_with("https://")) {
        return (vec![], "text/plain", 400);
    }
    if !remote {
        let ext = PathBuf::from(&src).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if !PIC_EXT.contains(&ext.as_str()) {
            return (vec![], "text/plain", 403);
        }
    }
    // a local file replaced at the same path must not keep its old cached version
    let stamp = if remote { String::new() } else { fs::metadata(&src).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs().to_string()).unwrap_or_default() };
    let key = format!("{:016x}_{w}", fnv(&format!("{src}{stamp}")));
    let _ = fs::create_dir_all(&cache);
    for ext in ["jpg", "png"] {
        let p = cache.join(format!("{key}.{ext}"));
        if let Ok(b) = fs::read(&p) {
            // still in use: its date moves, once a day at most
            if let Ok(f) = fs::metadata(&p).and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default().as_secs() > 86400).and_then(|old| if old { fs::File::options().write(true).open(&p).map(Some) } else { Ok(None) }) {
                let _ = f.map(|f| f.set_modified(std::time::SystemTime::now()));
            }
            return (b, if ext == "png" { "image/png" } else { "image/jpeg" }, 200);
        }
    }
    let _permit = LIMIT.get_or_init(|| Semaphore::new(6)).acquire().await;
    let raw = if remote {
        match http.get(&src).send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => match r.bytes().await { Ok(b) => b.to_vec(), Err(_) => return (vec![], "text/plain", 502) },
            Err(_) => return (vec![], "text/plain", 404),
        }
    } else {
        match fs::read(&src) { Ok(b) => b, Err(_) => return (vec![], "text/plain", 404) }
    };
    let out = tauri::async_runtime::spawn_blocking(move || shrink(raw, w)).await.unwrap_or_default();
    let (bytes, png) = out;
    if bytes.is_empty() {
        return (vec![], "text/plain", 500);
    }
    let m = mime(&bytes);
    // formats the image crate cannot decode (gif, webp, bmp) are served as they are, not cached
    if m == "image/png" || m == "image/jpeg" {
        let _ = fs::write(cache.join(format!("{key}.{}", if png { "png" } else { "jpg" })), &bytes);
        written(&cache, bytes.len() as u64);
    }
    (bytes, m, 200)
}

/// Resize to `w` px wide (keeps ratio, never upscales). Transparent images stay PNG.
fn shrink(raw: Vec<u8>, w: u32) -> (Vec<u8>, bool) {
    let Ok(img) = image::load_from_memory(&raw) else { return (raw.clone(), mime(&raw) == "image/png") };
    let alpha = img.color().has_alpha();
    let img = if w > 0 && img.width() > w {
        let h = (img.height() as f64 * w as f64 / img.width() as f64).round().max(1.0) as u32;
        img.resize_exact(w, h, image::imageops::FilterType::Triangle)
    } else if !alpha && mime(&raw) == "image/jpeg" {
        return (raw, false); // already small enough: keep original bytes
    } else {
        img
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    if alpha {
        if img.write_to(&mut buf, image::ImageFormat::Png).is_err() { return (vec![], true) }
        (buf.into_inner(), true)
    } else {
        let rgb = img.to_rgb8();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 86);
        if enc.encode_image(&rgb).is_err() { return (vec![], false) }
        (buf.into_inner(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_query() {
        let (p, q) = query("http://img.localhost/t?w=300&u=https%3A%2F%2Fcdn.x%2Fa%20b.jpg%3Fh%3D1");
        assert_eq!(p, "t");
        assert_eq!(q["w"], "300");
        assert_eq!(q["u"], "https://cdn.x/a b.jpg?h=1");
        assert_eq!(pct_decode("%E2%9C%93ok%"), "✓ok%");
    }
    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb([10, 200, 30]))).write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        buf.into_inner()
    }
    #[test]
    fn shrinks_but_never_upscales() {
        let (b, png) = shrink(jpeg(1200, 1800), 300);
        let i = image::load_from_memory(&b).unwrap();
        assert_eq!((i.width(), i.height(), png), (300, 450, false));
        let small = jpeg(200, 300);
        let (b2, _) = shrink(small.clone(), 300);
        assert_eq!(b2, small, "smaller image must be served untouched");
    }
    #[test]
    fn cache_keeps_the_latest_pictures() {
        let d = std::env::temp_dir().join(format!("ultimate-img-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        for i in 0..10u64 {
            let p = d.join(format!("{i}.jpg"));
            fs::write(&p, vec![0u8; 100]).unwrap();
            fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + i)).unwrap();
        }
        trim(&d, 1000);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 10);
        trim(&d, 500);
        let mut left: Vec<String> = fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["6.jpg", "7.jpg", "8.jpg", "9.jpg"]);
        let _ = fs::remove_dir_all(&d);
    }
    #[test]
    fn keeps_transparency_as_png() {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(800, 200, image::Rgba([0, 0, 0, 0]))).write_to(&mut buf, image::ImageFormat::Png).unwrap();
        let (_, png) = shrink(buf.into_inner(), 400);
        assert!(png);
    }
}
