//! `hoist serve`: the player over HTTP on this machine, with the headers
//! that let a page share memory between threads (cross-origin isolation),
//! which a page opened from disk can't. And, at `/games/`, the modules and
//! packed discs in a folder of games, which the player loads in pieces.

use crate::option;
use hoist_util::json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where the folder of games is.
const GAMES: &str = "/games/";

pub fn serve(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let port: u16 = match option(&mut args, "--port")? {
        Some(p) => p.parse().map_err(|_| "--port takes a number")?,
        None => 8064,
    };
    let games = option(&mut args, "--games")?;
    let delay = match option(&mut args, "--delay")? {
        Some(ms) => ms.parse().map_err(|_| "--delay takes milliseconds")?,
        None => 0,
    };
    let speed: Option<f64> = match option(&mut args, "--speed")? {
        Some(s) => match s.parse() {
            Ok(s) if (0.01..=100_000.0).contains(&s) => Some(s),
            _ => return Err("--speed takes megabits a second".into()),
        },
        None => None,
    };
    let [player] = &args[..] else {
        return Err("give the player's folder".into());
    };
    if games.is_none() && (delay != 0 || speed.is_some()) {
        return Err("--delay and --speed are for discs: give --games too".into());
    }
    let folder = |dir: &str| std::fs::canonicalize(dir).map_err(|e| format!("{dir}: {e}"));
    let site = Arc::new(Site {
        player: folder(player)?,
        games: games.as_deref().map(folder).transpose()?,
        link: Link::new(Duration::from_millis(delay), speed),
    });
    let listener =
        TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("port {port}: {e}"))?;
    eprintln!(
        "serving {} at http://localhost:{port}/",
        site.player.display()
    );
    if let Some(games) = &site.games {
        eprintln!("with the games in {}", games.display());
    }
    site.answer_all(&listener);
    Ok(ExitCode::SUCCESS)
}

/// What is served.
struct Site {
    player: PathBuf,
    games: Option<PathBuf>,
    link: Link,
}

/// What a request gets.
enum Body {
    Text(&'static str, String),
    File(PathBuf, File, u64),
}

impl Site {
    fn answer_all(self: &Arc<Site>, listener: &TcpListener) {
        for stream in listener.incoming().flatten() {
            let site = self.clone();
            std::thread::spawn(move || {
                // An error is a page that has gone.
                let _ = site.answer(stream);
            });
        }
    }

    /// Answer one request.
    fn answer(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut range = None;
        let mut header = String::new();
        while reader.read_line(&mut header)? > 2 {
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("range")
            {
                range = Some(value.trim().to_string());
            }
            header.clear();
        }
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
        let path = target.split(['?', '#']).next().unwrap_or("/");

        let (mut status, mut more) = ("200 OK", String::new());
        let body = if !matches!(method, "GET" | "HEAD") {
            status = "405 Method Not Allowed";
            Body::Text("text/plain", String::new())
        } else if let Some(body) = decoded(path).and_then(|p| self.find(&p)) {
            body
        } else {
            status = "404 Not Found";
            Body::Text("text/plain", "not found\n".into())
        };
        let (kind, size) = match &body {
            Body::Text(kind, text) => (*kind, text.len() as u64),
            Body::File(path, _, size) => (content_type(path), *size),
        };
        let mut part = 0..size;
        if let Body::File(..) = body {
            more = "Accept-Ranges: bytes\r\n".into();
            match range.and_then(|r| asked(&r, size)) {
                None => {}
                Some(Ok(asked)) => {
                    status = "206 Partial Content";
                    let (first, last) = (asked.start, asked.end - 1);
                    more += &format!("Content-Range: bytes {first}-{last}/{size}\r\n");
                    part = asked;
                }
                Some(Err(())) => {
                    status = "416 Range Not Satisfiable";
                    more += &format!("Content-Range: bytes */{size}\r\n");
                    part = 0..0;
                }
            }
        }
        // Only a disc comes over the slow connection being imitated.
        let link = match &body {
            Body::File(path, ..) if is_disc(path) => Some(&self.link),
            _ => None,
        };
        if let Some(link) = link {
            std::thread::sleep(link.delay);
        }
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{more}\
             Cross-Origin-Opener-Policy: same-origin\r\n\
             Cross-Origin-Embedder-Policy: require-corp\r\n\
             Cache-Control: no-cache\r\nConnection: close\r\n\r\n",
            part.end - part.start
        )?;
        if method == "HEAD" {
            return Ok(());
        }
        match body {
            Body::Text(_, text) => stream.write_all(text.as_bytes()),
            Body::File(_, mut file, _) => {
                file.seek(SeekFrom::Start(part.start))?;
                send(&mut file.take(part.end - part.start), &mut stream, link)
            }
        }
    }

    /// What the URL path `path` names, if there is such a thing.
    fn find(&self, path: &str) -> Option<Body> {
        let file = match (&self.games, path.strip_prefix(GAMES)) {
            (Some(games), Some("")) => {
                let mut found = Vec::new();
                modules(games, "", &mut found);
                found.sort();
                return Some(Body::Text(
                    "application/json",
                    Value::from(found).to_string(),
                ));
            }
            // No ROMs or BIOSes: only what a player loads.
            (Some(games), Some(path)) => {
                local(games, path).filter(|f| is_disc(f) || has_extension(f, "wasm"))?
            }
            _ => {
                let file = local(&self.player, path)?;
                if file.is_dir() {
                    file.join("index.html")
                } else {
                    file
                }
            }
        };
        let open = File::open(&file).ok()?;
        let about = open.metadata().ok()?;
        about.is_file().then(|| Body::File(file, open, about.len()))
    }
}

/// Copy `from` to `to`, at the speed of `link`.
fn send(from: &mut impl Read, to: &mut impl Write, link: Option<&Link>) -> std::io::Result<()> {
    let mut piece = [0; 16 << 10];
    loop {
        let n = from.read(&mut piece)?;
        if n == 0 {
            return to.flush();
        }
        if let Some(link) = link {
            link.carry(n);
        }
        to.write_all(&piece[..n])?;
    }
}

/// A connection to imitate, which every request shares.
struct Link {
    /// From a request to the start of its answer.
    delay: Duration,
    /// How long a byte takes, in seconds.
    byte: f64,
    /// When it has carried all it was given.
    free: Mutex<Instant>,
}

impl Link {
    /// One of `speed` megabits a second, or as fast as it goes.
    fn new(delay: Duration, speed: Option<f64>) -> Link {
        Link {
            delay,
            byte: speed.map_or(0.0, |s| 8.0 / (s * 1e6)),
            free: Mutex::new(Instant::now()),
        }
    }

    /// Wait until `bytes` more have been carried.
    fn carry(&self, bytes: usize) {
        let done = {
            let mut free = self.free.lock().unwrap();
            *free = (*free).max(Instant::now()) + Duration::from_secs_f64(bytes as f64 * self.byte);
            *free
        };
        std::thread::sleep(done.saturating_duration_since(Instant::now()));
    }
}

/// Add the path of every module in `dir` and the folders in it, which `at`
/// goes before. Leaves out folders it can't read.
fn modules(dir: &Path, at: &str, found: &mut Vec<String>) {
    for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (Ok(kind), Ok(name)) = (item.file_type(), item.file_name().into_string()) else {
            continue;
        };
        if kind.is_dir() {
            modules(&item.path(), &format!("{at}{name}/"), found);
        } else if has_extension(&item.path(), "wasm") {
            found.push(format!("{at}{name}"));
        }
    }
}

/// A URL's path with its `%20`s and the like decoded.
fn decoded(path: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut rest = path.bytes();
    while let Some(b) = rest.next() {
        out.push(if b == b'%' {
            let mut digit = || (rest.next()? as char).to_digit(16);
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        });
    }
    String::from_utf8(out).ok()
}

/// The bytes a `Range` header asks for of `size`: an error if there are
/// none there. `None` is all of them: it asks in a way that needn't be
/// answered, such as for several ranges.
fn asked(range: &str, size: u64) -> Option<Result<Range<u64>, ()>> {
    let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
    let part = if first.is_empty() {
        size.saturating_sub(last.parse().ok()?)..size
    } else {
        let first: u64 = first.parse().ok()?;
        let last = match last {
            "" => u64::MAX,
            last => last.parse().ok()?,
        };
        if last < first {
            return None;
        }
        first..last.saturating_add(1).min(size)
    };
    Some(if part.is_empty() { Err(()) } else { Ok(part) })
}

/// The file a URL path names under `dir`, or `None` if it would leave
/// `dir`.
fn local(dir: &Path, path: &str) -> Option<PathBuf> {
    let mut out = dir.to_path_buf();
    for part in Path::new(path.trim_start_matches('/')).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn extension(file: &Path) -> &str {
    file.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn has_extension(file: &Path, wanted: &str) -> bool {
    extension(file) == wanted
}

/// Whether `file` is part of a packed game: its index, its disc map, or a
/// disc's data.
fn is_disc(file: &Path) -> bool {
    let number = extension(file).strip_prefix("disc");
    has_extension(file, "index")
        || has_extension(file, "discmap")
        || number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn content_type(file: &Path) -> &'static str {
    match extension(file) {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "json" => "application/json",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        let dir = Path::new("/srv/web");
        assert_eq!(local(dir, "/js/host.js"), Some(dir.join("js/host.js")));
        assert_eq!(local(dir, "/../secret"), None);
        assert_eq!(local(dir, "/js/../../secret"), None);
        let hidden = decoded("/%2e%2E/secret").unwrap();
        assert_eq!(local(dir, &hidden), None);
    }

    #[test]
    fn paths_are_decoded() {
        assert_eq!(decoded("/A%20%28B%29.wasm").unwrap(), "/A (B).wasm");
        assert_eq!(decoded("/Pok%C3%A9mon").unwrap(), "/Pokémon");
        for bad in ["/%", "/%2", "/%zz", "/%ff"] {
            assert_eq!(decoded(bad), None, "{bad}");
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(asked("bytes=0-0", 10), Some(Ok(0..1)));
        assert_eq!(asked("bytes=4-", 10), Some(Ok(4..10)));
        assert_eq!(asked("bytes=4-99", 10), Some(Ok(4..10)));
        assert_eq!(asked("bytes=-3", 10), Some(Ok(7..10)));
        assert_eq!(asked("bytes=-99", 10), Some(Ok(0..10)));
        assert_eq!(asked("bytes=10-", 10), Some(Err(())));
        assert_eq!(asked("bytes=-0", 10), Some(Err(())));
        for whole in ["bytes=5-4", "bytes=0-1,4-5", "bytes=x-", "lines=0-1", "-"] {
            assert_eq!(asked(whole, 10), None, "{whole}");
        }
    }

    #[test]
    fn a_link_is_shared() {
        // 80 kB at 8 Mbit/s, on two requests at once: 80 ms in all.
        let link = Link::new(Duration::ZERO, Some(8.0));
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| (0..4).for_each(|_| link.carry(10_000)));
            }
        });
        assert!(start.elapsed() >= Duration::from_millis(80));
    }

    #[test]
    fn games_are_served_in_pieces() {
        let dir = std::env::temp_dir().join(format!("hoist-serve-{}", std::process::id()));
        let game = dir.join("games/psx/A (B)");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::write(dir.join("web/index.html"), "player").unwrap();
        for name in ["A.wasm", "A.index", "A.disc1", "A.bin"] {
            std::fs::write(game.join(name), "0123456789").unwrap();
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let at = listener.local_addr().unwrap();
        let site = Arc::new(Site {
            player: dir.join("web"),
            games: Some(dir.join("games")),
            link: Link::new(Duration::ZERO, None),
        });
        std::thread::spawn(move || site.answer_all(&listener));
        // The status, and the headers and body.
        let get = |path: &str, header: &str| {
            let mut stream = TcpStream::connect(at).unwrap();
            write!(stream, "GET {path} HTTP/1.1\r\n{header}\r\n").unwrap();
            let mut all = String::new();
            stream.read_to_string(&mut all).unwrap();
            let (status, rest) = all.split_once("\r\n").unwrap();
            (status[9..12].to_string(), rest.to_string())
        };
        let (status, page) = get("/", "");
        assert!(status == "200" && page.ends_with("\r\n\r\nplayer"));
        let (_, list) = get("/games/", "");
        assert!(list.ends_with("\r\n\r\n[\"psx/A (B)/A.wasm\"]"), "{list}");
        let disc = "/games/psx/A%20(B)/A.disc1";
        let (status, part) = get(disc, "range: bytes=2-4\r\n");
        assert!(status == "206" && part.ends_with("\r\n\r\n234"));
        assert!(part.contains("Content-Range: bytes 2-4/10\r\n"));
        let (status, all) = get(disc, "");
        assert!(status == "200" && all.ends_with("\r\n\r\n0123456789"));
        let (status, none) = get(disc, "Range: bytes=10-\r\n");
        assert!(status == "416" && none.contains("Content-Range: bytes */10\r\n"));
        // Nothing a game is built from.
        assert_eq!(get("/games/psx/A%20(B)/A.bin", "").0, "404");
        assert_eq!(get("/games/psx", "").0, "404");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
