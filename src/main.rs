// Launcher fan-made : fenêtre CEF (Chromium Embedded Framework) pilotée par Rust.
// Pas d'Electron. Un mini serveur HTTP local (127.0.0.1) sert :
//   - /__launcher/  : le menu du launcher (ui/index.html, embarqué dans l'exe)
//   - tout le reste : les fichiers du dossier "game_dir" (ex: game.html)
// Le serveur envoie les en-têtes d'isolation cross-origin (COOP/COEP) pour
// que SharedArrayBuffer / WebAssembly threads fonctionnent.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use cef::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;

const INDEX_HTML: &str = include_str!("../ui/index.html");

// ---------------------------------------------------------------------------
// Config (launcher.json à côté de l'exe)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Config {
    game_dir: PathBuf,
    entry: String,
    port: u16,
}

fn launcher_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn read_config() -> Config {
    let base = launcher_dir();
    let path = base.join("launcher.json");
    if !path.exists() {
        let default = "{\n  \"game_dir\": \"game\",\n  \"entry\": \"game.html\",\n  \"port\": 47831\n}\n";
        let _ = std::fs::write(&path, default);
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::json!({}));
    let dir = v["game_dir"].as_str().unwrap_or("game");
    let mut game_dir = PathBuf::from(dir);
    if game_dir.is_relative() {
        game_dir = base.join(game_dir);
    }
    Config {
        game_dir,
        entry: v["entry"].as_str().unwrap_or("game.html").to_string(),
        port: v["port"].as_u64().unwrap_or(47831) as u16,
    }
}

// ---------------------------------------------------------------------------
// Mini serveur HTTP local (loopback uniquement)
// ---------------------------------------------------------------------------

fn mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "wasm" => "application/wasm",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "ogg" | "oga" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "txt" | "xml" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

const ISOLATION: &str = "Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: credentialless\r\n";

fn send_simple(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        ctype,
        body.len(),
        ISOLATION
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && i + 2 <= b.len() - 1 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Transforme une URL en chemin dans game_dir, en refusant toute sortie du dossier.
fn resolve(cfg: &Config, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(url_path);
    let mut p = cfg.game_dir.clone();
    let mut any = false;
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains('\\') || seg.contains(':') {
            return None;
        }
        p.push(seg);
        any = true;
    }
    if !any {
        p.push(&cfg.entry);
    }
    Some(p)
}

fn parse_range(range: &Option<String>, len: u64) -> Option<(u64, u64)> {
    let r = range.as_ref()?.strip_prefix("bytes=")?;
    let (a, b) = r.split_once('-')?;
    if len == 0 {
        return None;
    }
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        let start = len.saturating_sub(n);
        return Some((start, len - 1));
    }
    let start: u64 = a.parse().ok()?;
    let end: u64 = if b.is_empty() { len - 1 } else { b.parse().ok()? };
    if start >= len || start > end {
        return None;
    }
    Some((start, end.min(len - 1)))
}

fn serve_file(stream: &mut TcpStream, path: &Path, range: Option<String>, head_only: bool) {
    let mut f = match File::open(path) {
        Ok(f) if path.is_file() => f,
        _ => return send_simple(stream, "404 Not Found", "text/plain", b"404"),
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let cache = if mime(path).starts_with("text/html") {
        "no-cache"
    } else {
        "max-age=600"
    };
    let (status, start, end, extra) = match parse_range(&range, len) {
        Some((s, e)) => (
            "206 Partial Content",
            s,
            e,
            format!("Content-Range: bytes {}-{}/{}\r\n", s, e, len),
        ),
        None => ("200 OK", 0, len.saturating_sub(1), String::new()),
    };
    let body_len = if len == 0 { 0 } else { end - start + 1 };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n{}{}Cache-Control: {}\r\nConnection: close\r\n\r\n",
        status,
        mime(path),
        body_len,
        extra,
        ISOLATION,
        cache
    );
    if stream.write_all(head.as_bytes()).is_err() || head_only || body_len == 0 {
        return;
    }
    if f.seek(SeekFrom::Start(start)).is_ok() {
        let _ = std::io::copy(&mut f.take(body_len), stream);
    }
}

fn handle(mut stream: TcpStream, cfg: Config) {
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        data.extend_from_slice(&buf[..n]);
        if data.windows(4).any(|w| w == b"\r\n\r\n") || data.len() > 16384 {
            break;
        }
    }
    let req = String::from_utf8_lossy(&data).to_string();
    let mut lines = req.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let range = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.eq_ignore_ascii_case("range") {
            Some(v.trim().to_string())
        } else {
            None
        }
    });
    let path = target.split('?').next().unwrap_or("/");
    let head_only = method == "HEAD";

    match path {
        "/__launcher" | "/__launcher/" => {
            send_simple(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes())
        }
        "/__launcher/api/status" => {
            let found = cfg.game_dir.join(&cfg.entry).is_file();
            let body = serde_json::json!({
                "found": found,
                "dir": cfg.game_dir.to_string_lossy(),
                "entry": cfg.entry
            })
            .to_string();
            send_simple(&mut stream, "200 OK", "application/json", body.as_bytes())
        }
        _ => match resolve(&cfg, path) {
            Some(p) => serve_file(&mut stream, &p, range, head_only),
            None => send_simple(&mut stream, "403 Forbidden", "text/plain", b"403"),
        },
    }
}

fn start_server(cfg: Config) -> u16 {
    // Port fixe : garde la même origine entre deux lancements, donc les
    // sauvegardes (localStorage / IndexedDB) du jeu sont conservées.
    let listener = TcpListener::bind(("127.0.0.1", cfg.port))
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .expect("impossible d'ouvrir le serveur local");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let c = cfg.clone();
            thread::spawn(move || handle(s, c));
        }
    });
    port
}

// ---------------------------------------------------------------------------
// CEF
// ---------------------------------------------------------------------------

wrap_client! {
    struct LauncherClient;
    impl Client {}
}

wrap_browser_view_delegate! {
    struct LauncherBrowserViewDelegate;
    impl ViewDelegate {}
    impl BrowserViewDelegate {}
}

wrap_window_delegate! {
    struct LauncherWindowDelegate {
        browser_view: BrowserView,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 1280, height: 720 }
        }
    }
    impl PanelDelegate {}
    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            if let Some(window) = window {
                let mut view = self.browser_view.clone();
                window.add_child_view(Some(&mut (&mut view).into()));
                window.set_title(Some(&CefString::from("GTA V - Fan Launcher")));
                window.show();
            }
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            quit_message_loop();
        }
        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
    }
}

wrap_browser_process_handler! {
    struct LauncherBrowserProcessHandler {
        url: String,
    }
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            let mut client = LauncherClient::new();
            let url = CefString::from(self.url.as_str());
            let mut delegate = LauncherBrowserViewDelegate::new();
            let browser_view = browser_view_create(
                Some(&mut client),
                Some(&url),
                Some(&BrowserSettings::default()),
                None,
                None,
                Some(&mut delegate),
            );
            if let Some(bv) = browser_view {
                let mut wd = LauncherWindowDelegate::new(bv);
                window_create_top_level(Some(&mut wd));
            }
        }
    }
}

wrap_app! {
    struct LauncherApp {
        url: String,
    }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(LauncherBrowserProcessHandler::new(self.url.clone()))
        }
    }
}

fn main() {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = args::Args::new();
    let cmd = args.as_cmd_line().unwrap();
    let is_browser_process = cmd.has_switch(Some(&CefString::from("type"))) != 1;

    // Le serveur local ne démarre que dans le process principal
    let url = if is_browser_process {
        format!("http://127.0.0.1:{}/__launcher/", start_server(read_config()))
    } else {
        String::new()
    };

    let sandbox = sandbox_info::SandboxInfo::new();
    let mut app = LauncherApp::new(url);

    let ret = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        sandbox.as_mut_ptr(),
    );
    if !is_browser_process {
        // process enfant CEF (GPU, renderer...) : terminé
        std::process::exit(ret);
    }

    let cache = launcher_dir().join("cef_cache");
    let settings = Settings {
        no_sandbox: 1,
        root_cache_path: CefString::from(cache.to_string_lossy().as_ref()),
        ..Default::default()
    };

    let ok = initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        sandbox.as_mut_ptr(),
    );
    assert_eq!(ok, 1, "Échec d'initialisation de CEF");

    run_message_loop();
    shutdown();
}
